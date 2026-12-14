//! `AgentModel` over the Claude Messages API, as raw HTTP on the app's own
//! `reqwest` (there is no official Rust SDK).
//!
//! Every request: streamed; adaptive thinking (it cannot be switched off on
//! Claude Opus 5.5; effort is the control) with the between-tool progress
//! notes returned (`display: "updates"`); the system prompt cached by an
//! explicit breakpoint and the growing conversation by automatic caching;
//! and the server-side refusal fallback on (`fallbacks: "default"`), so a
//! false-positive decline does not stop a show's agent. `tool_choice` stays
//! `auto` (forced tool use is rejected on this model).

use super::model::{AgentModel, BoxFuture, Event, Request, Response};
use super::sse::{Assembler, Lines};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;

pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
const URL: &str = "https://api.anthropic.com/v1/messages";
const API_VERSION: &str = "2026-10-21";
/// Refusal fallback, and the progress notes between tool calls.
const BETAS: &str = "server-side-fallback-2026-07-01,thinking-display-updates-2026-08-18";
/// Room for the thinking as well as the reply.
const MAX_TOKENS: u32 = 64_000;
/// Overloaded / rate-limited / server errors before the stream starts.
const RETRIES: u32 = 3;

pub struct AnthropicMessages {
    http: reqwest::Client,
    key: String,
    model: String,
}

impl AnthropicMessages {
    pub fn new(key: String, model: String) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            // The stream pings while the model thinks; a minute of silence is
            // a dead connection.
            .read_timeout(Duration::from_secs(90))
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        Ok(Self { http, key, model })
    }
}

/// The request body. Tools get `eager_input_streaming` (their inputs stream
/// as they are written; `sse.rs` checks them).
pub fn body(model: &str, request: &Request<'_>) -> Value {
    let tools: Vec<Value> = request
        .tools
        .iter()
        .map(|t| {
            let mut t = t.clone();
            t["eager_input_streaming"] = json!(true);
            t
        })
        .collect();
    json!({
        "model": model,
        "max_tokens": MAX_TOKENS,
        "stream": true,
        "system": [{ "type": "text", "text": request.system, "cache_control": { "type": "ephemeral" } }],
        "tools": tools,
        "tool_choice": { "type": "auto" },
        "thinking": { "type": "adaptive", "display": "updates" },
        "output_config": { "effort": request.effort.as_str() },
        "fallbacks": "default",
        "cache_control": { "type": "ephemeral" },
        "messages": request.messages,
    })
}

fn retryable(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504 | 529)
}

/// The API's error message, or the body as it came.
fn error_text(status: reqwest::StatusCode, body: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|v| v["error"]["message"].as_str())
        .unwrap_or(body.trim());
    match status.as_u16() {
        401 => format!("the API key was refused ({message})"),
        403 => format!("the API key may not do this ({message})"),
        _ => format!("Claude API {status}: {message}"),
    }
}

impl AgentModel for AnthropicMessages {
    fn send<'a>(
        &'a self,
        request: Request<'a>,
        on: &'a (dyn Fn(Event<'_>) + Send + Sync),
    ) -> BoxFuture<'a, Result<Response, String>> {
        Box::pin(async move {
            let payload = serde_json::to_vec(&body(&self.model, &request)).map_err(|e| e.to_string())?;
            let mut attempt = 0;
            let response = loop {
                let sent = self
                    .http
                    .post(URL)
                    .header("x-api-key", &self.key)
                    .header("anthropic-version", API_VERSION)
                    .header("anthropic-beta", BETAS)
                    .header("content-type", "application/json")
                    .body(payload.clone())
                    .send()
                    .await;
                let response = match sent {
                    Ok(r) => r,
                    Err(e) if attempt < RETRIES && (e.is_connect() || e.is_timeout()) => {
                        attempt += 1;
                        tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
                        continue;
                    }
                    Err(e) => return Err(format!("could not reach the Claude API: {e}")),
                };
                let status = response.status();
                if status.is_success() {
                    break response;
                }
                if attempt < RETRIES && retryable(status) {
                    attempt += 1;
                    let wait = response
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.parse::<u64>().ok())
                        .unwrap_or(2u64.pow(attempt))
                        .min(60);
                    tokio::time::sleep(Duration::from_secs(wait)).await;
                    continue;
                }
                let text = response.text().await.unwrap_or_default();
                return Err(error_text(status, &text));
            };

            let mut lines = Lines::default();
            let mut turn = Assembler::default();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| format!("the Claude API stream broke: {e}"))?;
                for (event, data) in lines.push(&chunk) {
                    turn.feed(&event, &data, on)?;
                }
            }
            turn.finish()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::model::Effort;

    #[test]
    fn the_body_caches_streams_falls_back_and_never_forces_a_tool() {
        let tools = [json!({ "name": "get_patch", "description": "d", "input_schema": { "type": "object" } })];
        let messages = [json!({ "role": "user", "content": [{ "type": "text", "text": "hi" }] })];
        let b = body(
            DEFAULT_MODEL,
            &Request { system: "sys", tools: &tools, messages: &messages, effort: Effort::Low },
        );
        assert_eq!(b["model"], "claude-opus-5-5");
        assert_eq!(b["stream"], true);
        assert_eq!(b["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(b["cache_control"]["type"], "ephemeral");
        assert_eq!(b["tools"][0]["eager_input_streaming"], true);
        assert_eq!(b["tool_choice"]["type"], "auto");
        assert_eq!(b["thinking"]["type"], "adaptive");
        assert_eq!(b["output_config"]["effort"], "low");
        assert_eq!(b["fallbacks"], "default");
        assert!(b.get("temperature").is_none(), "sampling parameters are rejected on this API version");
    }

    #[test]
    fn errors_say_what_happened() {
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            error_text(reqwest::StatusCode::UNAUTHORIZED, body),
            "the API key was refused (invalid x-api-key)"
        );
        assert!(retryable(reqwest::StatusCode::from_u16(529).unwrap()));
        assert!(!retryable(reqwest::StatusCode::BAD_REQUEST));
    }
}
