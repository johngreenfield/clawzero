use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use clawzero_common::config::VoiceConfig;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

use crate::audio::{AudioEngine, MAX_TTS_WAV_BYTES};

/// Default HTTP request timeout for STT transcription and direct TTS synthesis.
pub const VOICE_HTTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum characters retained after sanitizing assistant text for TTS playback.
pub const MAX_TTS_SANITIZED_CHARS: usize = 1_000;

/// Origin of an outgoing prompt turn, controlling the spoken-reply policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOrigin {
    Voice,
    Typed,
}

/// Evaluate the spoken-reply policy:
/// - Voice (PTT) prompt replies are ALWAYS spoken aloud when `speaker_enabled == true`.
/// - Typed prompt replies are spoken aloud only when `tts_for_typed_prompts && speaker_enabled`.
pub fn should_speak_reply(
    origin: PromptOrigin,
    tts_for_typed_prompts: bool,
    speaker_enabled: bool,
) -> bool {
    if !speaker_enabled {
        return false;
    }
    match origin {
        PromptOrigin::Voice => true,
        PromptOrigin::Typed => tts_for_typed_prompts,
    }
}

/// Strip markdown formatting and code blocks from assistant text and clamp cleanly
/// to ~1000 characters on a sentence or word boundary for natural TTS playback.
pub fn sanitize_text_for_tts(text: &str) -> String {
    // 1. Replace fenced code blocks (```...```) with " code block ".
    let mut no_fences = String::with_capacity(text.len());
    let mut remaining = text;
    while let Some(start) = remaining.find("```") {
        no_fences.push_str(&remaining[..start]);
        let after_open = &remaining[start + 3..];
        if let Some(end) = after_open.find("```") {
            no_fences.push_str(" code block ");
            remaining = &after_open[end + 3..];
        } else {
            no_fences.push_str(" code block ");
            remaining = "";
            break;
        }
    }
    no_fences.push_str(remaining);

    // 2. Strip leading markdown prefixes per line (#, >, bullets) and inline tokens (**, *, `, __).
    let mut cleaned = String::with_capacity(no_fences.len());
    for raw_line in no_fences.lines() {
        let mut line = raw_line.trim();
        while let Some(rest) = line.strip_prefix('#') {
            line = rest.trim_start();
        }
        while let Some(rest) = line.strip_prefix('>') {
            line = rest.trim_start();
        }
        if let Some(rest) = line
            .strip_prefix("- ")
            .or_else(|| line.strip_prefix("* "))
            .or_else(|| line.strip_prefix("+ "))
        {
            line = rest.trim_start();
        }
        if !line.is_empty() {
            if !cleaned.is_empty() {
                cleaned.push(' ');
            }
            for ch in line.chars() {
                if matches!(ch, '*' | '`' | '_') {
                    continue;
                }
                cleaned.push(ch);
            }
        }
    }

    // 3. Collapse whitespace cleanly.
    let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_TTS_SANITIZED_CHARS {
        return collapsed;
    }

    // 4. Cap at MAX_TTS_SANITIZED_CHARS on a sentence or word boundary.
    let prefix: String = collapsed.chars().take(MAX_TTS_SANITIZED_CHARS).collect();
    if let Some(pos) = prefix.rfind(['.', '!', '?']) {
        if pos >= MAX_TTS_SANITIZED_CHARS / 2 {
            return prefix[..=pos].trim().to_string();
        }
    }
    if let Some(pos) = prefix.rfind(' ') {
        if pos >= MAX_TTS_SANITIZED_CHARS / 2 {
            return prefix[..pos].trim().to_string();
        }
    }
    prefix.trim().to_string()
}

/// Parsed HTTP/HTTPS URL components (pure Rust, zero extra dependencies).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHttpUrl {
    https: bool,
    host: String,
    port: u16,
    host_header: String,
    path_and_query: String,
}

fn parse_http_url(raw: &str) -> Result<ParsedHttpUrl, String> {
    let trimmed = raw.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err("URL must start with http:// or https://".to_string());
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("URL missing host".to_string());
    }

    let default_port = if https { 443 } else { 80 };
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed
            .find(']')
            .ok_or_else(|| "invalid IPv6 host in URL".to_string())?;
        let host = bracketed[..end].to_string();
        let after = &bracketed[end + 1..];
        let port = if let Some(p_str) = after.strip_prefix(':') {
            p_str
                .parse::<u16>()
                .map_err(|_| format!("invalid port '{p_str}'"))?
        } else {
            default_port
        };
        (host, port)
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        let port = p_str
            .parse::<u16>()
            .map_err(|_| format!("invalid port '{p_str}'"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), default_port)
    };

    if host.is_empty() {
        return Err("URL missing host".to_string());
    }

    let host_header = if port == default_port {
        host.clone()
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };

    Ok(ParsedHttpUrl {
        https,
        host,
        port,
        host_header,
        path_and_query,
    })
}

/// Build an OpenAI-compatible `multipart/form-data` body for `/v1/audio/transcriptions`.
pub fn build_stt_multipart_body(
    boundary: &str,
    wav_bytes: &[u8],
    model: &str,
    language: Option<&str>,
) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);

    // 1. file part
    let _ = write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ptt.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(b"\r\n");

    // 2. model part
    let _ = write!(
        body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
    );

    // 3. optional language part
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
        );
    }

    let _ = write!(body, "--{boundary}--\r\n");
    body
}

/// Send an HTTP/1.1 `POST` request over `http://` or `https://` using `rustls` + `webpki-roots`
/// (zero extra crate dependencies), supporting both `Content-Length` and `Transfer-Encoding: chunked`.
pub async fn http_post(
    url: &str,
    content_type: &str,
    bearer_token: Option<&str>,
    body: Vec<u8>,
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<(u16, Vec<u8>), String> {
    let parsed = parse_http_url(url)?;
    let content_type = content_type.to_string();
    let auth = bearer_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let fut = tokio::task::spawn_blocking(move || {
        http_post_blocking(
            &parsed,
            &content_type,
            auth.as_deref(),
            &body,
            timeout,
            max_response_bytes,
        )
    });

    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| format!("HTTP request timed out after {}s", timeout.as_secs()))?
        .map_err(|e| format!("HTTP worker failed: {e}"))?
}

fn http_post_blocking(
    parsed: &ParsedHttpUrl,
    content_type: &str,
    bearer_token: Option<&str>,
    body: &[u8],
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<(u16, Vec<u8>), String> {
    let addr = format!("{}:{}", parsed.host, parsed.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS resolution failed for {}: {e}", parsed.host))?
        .next()
        .ok_or_else(|| format!("no address resolved for {}", parsed.host))?;

    let stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("TCP connect to {} failed: {e}", parsed.host_header))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let mut req_head = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: clawzero/{}\r\nConnection: close\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
        parsed.path_and_query,
        parsed.host_header,
        env!("CARGO_PKG_VERSION"),
        content_type,
        body.len()
    );
    if let Some(tok) = bearer_token {
        req_head.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    req_head.push_str("\r\n");

    if parsed.https {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let tls_cfg = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS config error: {e}"))?
            .with_root_certificates(root_store)
            .with_no_client_auth();
        let server_name = ServerName::try_from(parsed.host.clone())
            .map_err(|_| format!("invalid TLS server name '{}'", parsed.host))?;
        let conn = ClientConnection::new(Arc::new(tls_cfg), server_name)
            .map_err(|e| format!("TLS handshake init failed: {e}"))?;
        let mut tls_stream = StreamOwned::new(conn, stream);
        tls_stream
            .write_all(req_head.as_bytes())
            .and_then(|_| tls_stream.write_all(body))
            .and_then(|_| tls_stream.flush())
            .map_err(|e| format!("HTTPS write failed: {e}"))?;
        read_http_response(tls_stream, max_response_bytes)
    } else {
        let mut tcp = stream;
        tcp.write_all(req_head.as_bytes())
            .and_then(|_| tcp.write_all(body))
            .and_then(|_| tcp.flush())
            .map_err(|e| format!("HTTP write failed: {e}"))?;
        read_http_response(tcp, max_response_bytes)
    }
}

fn read_http_response<R: Read>(
    stream: R,
    max_response_bytes: usize,
) -> Result<(u16, Vec<u8>), String> {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let n = reader
        .read_line(&mut status_line)
        .map_err(|e| format!("failed reading HTTP status line: {e}"))?;
    if n == 0 {
        return Err("empty HTTP response".to_string());
    }

    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("malformed HTTP status line: {}", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut header_count = 0usize;
    loop {
        let mut line = String::new();
        let read_n = reader
            .read_line(&mut line)
            .map_err(|e| format!("failed reading HTTP headers: {e}"))?;
        if read_n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_count += 1;
        if header_count > 128 {
            return Err("too many HTTP response headers".to_string());
        }
        if let Some((name, val)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let val_trimmed = val.trim();
            if name_lower == "content-length" {
                content_length = val_trimmed.parse::<usize>().ok();
            } else if name_lower == "transfer-encoding"
                && val_trimmed.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body = if is_chunked {
        read_chunked_body(&mut reader, max_response_bytes)?
    } else if let Some(len) = content_length {
        if len > max_response_bytes {
            return Err(format!(
                "HTTP response ({len} bytes) exceeds {} byte limit",
                max_response_bytes
            ));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("failed reading HTTP body: {e}"))?;
        buf
    } else {
        let mut buf = Vec::new();
        let mut limited = reader.take((max_response_bytes as u64).saturating_add(1));
        limited
            .read_to_end(&mut buf)
            .map_err(|e| format!("failed reading HTTP body: {e}"))?;
        if buf.len() > max_response_bytes {
            return Err(format!(
                "HTTP response exceeds {} byte limit",
                max_response_bytes
            ));
        }
        buf
    };

    Ok((status_code, body))
}

fn read_chunked_body<R: BufRead>(
    reader: &mut R,
    max_response_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = reader
            .read_line(&mut size_line)
            .map_err(|e| format!("failed reading chunk size: {e}"))?;
        if n == 0 {
            break;
        }
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid chunk size '{hex_part}'"))?;
        if chunk_len == 0 {
            break;
        }
        if out.len().saturating_add(chunk_len) > max_response_bytes {
            return Err(format!(
                "chunked HTTP response exceeds {} byte limit",
                max_response_bytes
            ));
        }
        let start = out.len();
        out.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut out[start..])
            .map_err(|e| format!("failed reading chunk data: {e}"))?;

        // Consume trailing CRLF after chunk payload
        let mut crlf = String::new();
        let _ = reader.read_line(&mut crlf);
    }
    Ok(out)
}

/// Transcribe a 16 kHz mono WAV buffer via an OpenAI-compatible `/v1/audio/transcriptions` endpoint.
pub async fn transcribe_wav(voice: &VoiceConfig, wav_bytes: &[u8]) -> Result<String, String> {
    let url = voice
        .stt_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "STT not configured (set voice.stt_url)".to_string())?;

    let boundary = "----ClawZeroBoundary9f8e7d6c";
    let body = build_stt_multipart_body(
        boundary,
        wav_bytes,
        &voice.stt_model,
        voice.stt_language.as_deref(),
    );
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let (status, resp_bytes) = http_post(
        url,
        &content_type,
        voice.stt_api_key.as_deref(),
        body,
        VOICE_HTTP_TIMEOUT,
        1024 * 1024,
    )
    .await?;

    if !(200..300).contains(&status) {
        let preview = String::from_utf8_lossy(&resp_bytes);
        let short = preview.chars().take(120).collect::<String>();
        return Err(format!("STT HTTP {status}: {}", short.trim()));
    }

    let val: serde_json::Value = serde_json::from_slice(&resp_bytes)
        .map_err(|e| format!("invalid STT JSON response: {e}"))?;
    let text = val
        .get("text")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "STT response missing 'text' field".to_string())?;
    Ok(text.trim().to_string())
}

/// Synthesize speech directly via an optional OpenAI-compatible `/v1/audio/speech` endpoint.
pub async fn synthesize_direct_wav(voice: &VoiceConfig, text: &str) -> Result<Vec<u8>, String> {
    let url = voice
        .tts_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "direct TTS URL not configured".to_string())?;

    let mut payload = serde_json::Map::new();
    if let Some(ref model) = voice.tts_model {
        if !model.trim().is_empty() {
            payload.insert(
                "model".to_string(),
                serde_json::Value::String(model.clone()),
            );
        }
    }
    if let Some(ref v) = voice.tts_voice {
        if !v.trim().is_empty() {
            payload.insert("voice".to_string(), serde_json::Value::String(v.clone()));
        }
    }
    payload.insert(
        "input".to_string(),
        serde_json::Value::String(text.to_string()),
    );
    payload.insert(
        "response_format".to_string(),
        serde_json::Value::String("wav".to_string()),
    );

    let body = serde_json::to_vec(&serde_json::Value::Object(payload))
        .map_err(|e| format!("TTS request serialize failed: {e}"))?;

    let (status, resp_bytes) = http_post(
        url,
        "application/json",
        voice.stt_api_key.as_deref(),
        body,
        VOICE_HTTP_TIMEOUT,
        MAX_TTS_WAV_BYTES,
    )
    .await?;

    if !(200..300).contains(&status) {
        let preview = String::from_utf8_lossy(&resp_bytes);
        let short = preview.chars().take(120).collect::<String>();
        return Err(format!("TTS HTTP {status}: {}", short.trim()));
    }

    Ok(resp_bytes)
}

/// Play a WAV buffer over PipeWire/ALSA using `audio` with `lead_in_ms` silence pad and barge-in cancellation.
pub async fn play_tts_wav_interruptible(
    audio: &AudioEngine,
    device: &str,
    pw_runtime_dir: &str,
    wav_bytes: &[u8],
    lead_in_ms: u32,
    cancel: Arc<AtomicBool>,
) -> Result<u64, String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(0);
    }
    audio
        .play_wav_interruptible(device, pw_runtime_dir, wav_bytes, lead_in_ms, cancel)
        .await
        .map_err(|e| e.message().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn sanitizes_markdown_and_code_blocks_for_tts() {
        let raw = "# Heading\n> Quoted line\n- **Bold** and *italic* with `inline_code`\n```rust\nfn main() {}\n```\nDone!";
        let out = sanitize_text_for_tts(raw);
        assert!(!out.contains("```"));
        assert!(!out.contains("**"));
        assert!(!out.contains('`'));
        assert!(out.contains("Heading"));
        assert!(out.contains("code block"));
        assert!(out.contains("Done!"));

        // Clamps cleanly on a sentence boundary near 1000 chars
        let long = format!(
            "{} Final sentence that should be cut.",
            "Hello world. ".repeat(90)
        );
        let clamped = sanitize_text_for_tts(&long);
        assert!(clamped.chars().count() <= MAX_TTS_SANITIZED_CHARS);
        assert!(clamped.ends_with('.'));
    }

    #[test]
    fn enforces_spoken_reply_policy_for_voice_vs_typed() {
        // Voice replies are ALWAYS spoken when speaker is on, even if tts_for_typed_prompts is false
        assert!(should_speak_reply(PromptOrigin::Voice, false, true));
        assert!(should_speak_reply(PromptOrigin::Voice, true, true));
        assert!(!should_speak_reply(PromptOrigin::Voice, true, false));

        // Typed replies respect tts_for_typed_prompts
        assert!(!should_speak_reply(PromptOrigin::Typed, false, true));
        assert!(should_speak_reply(PromptOrigin::Typed, true, true));
        assert!(!should_speak_reply(PromptOrigin::Typed, true, false));
    }

    #[tokio::test]
    async fn stt_multipart_post_handles_content_length_and_chunked_responses() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            for req_idx in 0..2 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                // Read until full Content-Length body arrives
                loop {
                    let n = sock.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(head_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head_str = String::from_utf8_lossy(&buf[..head_end]);
                        let cl = head_str
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                if k.eq_ignore_ascii_case("content-length") {
                                    v.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + cl {
                            break;
                        }
                    }
                }

                let req_text = String::from_utf8_lossy(&buf);
                assert!(req_text.contains("POST /v1/audio/transcriptions HTTP/1.1"));
                assert!(req_text.contains("Authorization: Bearer secret-key-99"));
                assert!(req_text.contains("name=\"file\"; filename=\"ptt.wav\""));
                assert!(req_text.contains("Content-Type: audio/wav"));
                assert!(req_text.contains("name=\"model\""));
                assert!(req_text.contains("Systran/faster-whisper-small"));
                assert!(req_text.contains("name=\"language\""));
                assert!(req_text.contains("\r\n\r\nen\r\n"));

                if req_idx == 0 {
                    let body = r#"{"text":"  hello from content-length  "}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                } else {
                    let chunk1 = r#"{"text":"hello "#;
                    let chunk2 = r#"from chunked"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                        chunk1.len(),
                        chunk1,
                        chunk2.len(),
                        chunk2
                    );
                    sock.write_all(resp.as_bytes()).await.unwrap();
                }
            }
        });

        let voice = VoiceConfig {
            stt_url: Some(format!("http://{addr}/v1/audio/transcriptions")),
            stt_api_key: Some("secret-key-99".to_string()),
            ..VoiceConfig::default()
        };
        let fake_wav = crate::audio::build_wav_pcm16_mono(&[0u8; 320], 16_000);

        let t1 = transcribe_wav(&voice, &fake_wav)
            .await
            .expect("content-length STT");
        assert_eq!(t1, "hello from content-length");

        let t2 = transcribe_wav(&voice, &fake_wav)
            .await
            .expect("chunked STT");
        assert_eq!(t2, "hello from chunked");

        server.await.unwrap();
    }
}
