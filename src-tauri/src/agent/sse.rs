//! The Messages API's server-sent events, put back together into one turn.
//! Kept apart from the HTTP so it can be tested on recorded streams.
//!
//! Tool inputs stream as JSON fragments (`eager_input_streaming`), so
//! nothing upstream has checked them: each one is parsed strictly when its
//! block ends, and one that is not a JSON object is recorded in
//! `invalid_inputs` (and left `{}` in the block) instead of being guessed at.

use super::model::{Event, Response, Stop, Usage};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Splits a byte stream into (event, data) pairs.
#[derive(Default)]
pub struct Lines {
    buf: String,
    event: String,
    data: String,
}

impl Lines {
    /// Feed bytes; returns the events they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<(String, String)> {
        self.buf.push_str(&String::from_utf8_lossy(bytes));
        let mut out = Vec::new();
        while let Some(end) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=end).collect();
            let line = line.trim_end_matches(['\n', '\r']);
            if line.is_empty() {
                if !self.data.is_empty() || !self.event.is_empty() {
                    out.push((std::mem::take(&mut self.event), std::mem::take(&mut self.data)));
                }
            } else if let Some(v) = line.strip_prefix("event:") {
                self.event = v.trim_start().to_string();
            } else if let Some(v) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(v.strip_prefix(' ').unwrap_or(v));
            }
            // `id:`, `retry:` and `:` comments carry nothing we use.
        }
        out
    }
}

/// Builds one turn from its events.
#[derive(Default)]
pub struct Assembler {
    content: Vec<Value>,
    /// Tool input fragments, by block index.
    partial: HashMap<usize, String>,
    stop: Option<Stop>,
    usage: Usage,
    model: String,
    invalid: HashMap<String, String>,
    done: bool,
}

fn tokens(usage: &Value, key: &str) -> Option<u64> {
    usage.get(key).and_then(Value::as_u64)
}

impl Assembler {
    fn take_usage(&mut self, usage: &Value) {
        if let Some(n) = tokens(usage, "input_tokens") {
            self.usage.input = n;
        }
        if let Some(n) = tokens(usage, "output_tokens") {
            self.usage.output = n;
        }
        if let Some(n) = tokens(usage, "cache_creation_input_tokens") {
            self.usage.cache_write = n;
        }
        if let Some(n) = tokens(usage, "cache_read_input_tokens") {
            self.usage.cache_read = n;
        }
    }

    /// One event. An `error` event (overloaded mid-stream, say) fails the turn.
    pub fn feed(&mut self, event: &str, data: &str, on: &(dyn Fn(Event<'_>) + Send + Sync)) -> Result<(), String> {
        if event == "ping" || data.is_empty() {
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|e| format!("unreadable {event} event: {e}"))?;
        match v["type"].as_str().unwrap_or(event) {
            "message_start" => {
                self.model = v["message"]["model"].as_str().unwrap_or_default().to_string();
                self.take_usage(&v["message"]["usage"]);
            }
            "content_block_start" => {
                let index = v["index"].as_u64().unwrap_or(self.content.len() as u64) as usize;
                let block = v["content_block"].clone();
                if block["type"] == "tool_use" {
                    on(Event::Tool(block["name"].as_str().unwrap_or_default()));
                    self.partial.insert(index, String::new());
                }
                if index != self.content.len() {
                    return Err(format!("content block {index} arrived out of order"));
                }
                self.content.push(block);
            }
            "content_block_delta" => {
                let index = v["index"].as_u64().unwrap_or_default() as usize;
                let delta = &v["delta"];
                let Some(block) = self.content.get_mut(index) else {
                    return Err(format!("delta for missing content block {index}"));
                };
                let append = |block: &mut Value, key: &str, piece: &str| {
                    let s = block[key].as_str().unwrap_or_default().to_string() + piece;
                    block[key] = Value::String(s);
                };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let piece = delta["text"].as_str().unwrap_or_default();
                        append(block, "text", piece);
                        on(Event::Text(piece));
                    }
                    "thinking_delta" => {
                        let piece = delta["thinking"].as_str().unwrap_or_default();
                        append(block, "thinking", piece);
                        if !piece.is_empty() {
                            on(Event::Note(piece));
                        }
                    }
                    "signature_delta" => {
                        append(block, "signature", delta["signature"].as_str().unwrap_or_default());
                    }
                    "input_json_delta" => {
                        self.partial
                            .entry(index)
                            .or_default()
                            .push_str(delta["partial_json"].as_str().unwrap_or_default());
                    }
                    "citations_delta" => {
                        if !block["citations"].is_array() {
                            block["citations"] = json!([]);
                        }
                        if let Some(list) = block["citations"].as_array_mut() {
                            list.push(delta["citation"].clone());
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = v["index"].as_u64().unwrap_or_default() as usize;
                if let Some(raw) = self.partial.remove(&index) {
                    let block = &mut self.content[index];
                    let parsed = if raw.trim().is_empty() {
                        Ok(json!({}))
                    } else {
                        serde_json::from_str::<Value>(&raw)
                    };
                    match parsed {
                        Ok(input) if input.is_object() => block["input"] = input,
                        _ => {
                            block["input"] = json!({});
                            let id = block["id"].as_str().unwrap_or_default().to_string();
                            self.invalid.insert(id, raw);
                        }
                    }
                }
            }
            "message_delta" => {
                if let Some(reason) = v["delta"]["stop_reason"].as_str() {
                    self.stop = Some(match reason {
                        "end_turn" | "stop_sequence" => Stop::EndTurn,
                        "tool_use" => Stop::ToolUse,
                        "max_tokens" | "model_context_window_exceeded" => Stop::MaxTokens,
                        "pause_turn" => Stop::PauseTurn,
                        "refusal" => Stop::Refusal {
                            category: v["delta"]["stop_details"]["category"].as_str().map(str::to_string),
                        },
                        other => Stop::Other(other.to_string()),
                    });
                }
                self.take_usage(&v["usage"]);
            }
            "message_stop" => self.done = true,
            "error" => {
                return Err(format!(
                    "{}: {}",
                    v["error"]["type"].as_str().unwrap_or("error"),
                    v["error"]["message"].as_str().unwrap_or(data)
                ));
            }
            _ => {}
        }
        Ok(())
    }

    pub fn finish(self) -> Result<Response, String> {
        if !self.done {
            return Err("the stream ended before the message did".into());
        }
        let stop = self.stop.ok_or("the message ended without a stop reason")?;
        Ok(Response {
            content: echoable(self.content),
            stop,
            usage: self.usage,
            model: self.model,
            invalid_inputs: self.invalid,
        })
    }
}

/// After a model declined part-way and a fallback model carried on, what
/// came before the last `fallback` block is the declined model's: its
/// thinking and tool calls are not sent back (and never run). Text, the
/// `fallback` block itself, and everything after it are kept in place.
fn echoable(content: Vec<Value>) -> Vec<Value> {
    let Some(boundary) = content.iter().rposition(|b| b["type"] == "fallback") else {
        return content;
    };
    content
        .into_iter()
        .enumerate()
        .filter(|(i, b)| {
            *i >= boundary || !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking" | "tool_use" | "server_tool_use"))
        })
        .map(|(_, b)| b)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn run(stream: &str) -> (Result<Response, String>, Vec<String>) {
        let seen = Mutex::new(Vec::new());
        let on = |e: Event<'_>| seen.lock().unwrap().push(format!("{e:?}"));
        let mut lines = Lines::default();
        let mut asm = Assembler::default();
        // Split mid-line to prove the buffering.
        let bytes = stream.as_bytes();
        let mut events = lines.push(&bytes[..bytes.len() / 3]);
        events.extend(lines.push(&bytes[bytes.len() / 3..]));
        for (event, data) in events {
            if let Err(e) = asm.feed(&event, &data, &on) {
                return (Err(e), seen.into_inner().unwrap());
            }
        }
        (asm.finish(), seen.into_inner().unwrap())
    }

    const TOOL_TURN: &str = "event: message_start\r\n\
data: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":900,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\r\n\r\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Swapping the hue.\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: ping\n\
data: {\"type\":\"ping\"}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"edit_patch\",\"input\":{}}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"ops\\\": [\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"]}\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":1}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":42}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

    #[test]
    fn a_tool_turn_comes_back_whole() {
        let (r, seen) = run(TOOL_TURN);
        let r = r.unwrap();
        assert_eq!(r.stop, Stop::ToolUse);
        assert_eq!(r.model, "claude-opus-5-5");
        assert_eq!(r.usage, Usage { input: 10, output: 42, cache_write: 0, cache_read: 900 });
        assert_eq!(r.content[0]["thinking"], "Swapping the hue.");
        assert_eq!(r.content[0]["signature"], "sig");
        assert_eq!(r.content[1]["input"], json!({ "ops": [] }));
        assert!(r.invalid_inputs.is_empty());
        assert_eq!(seen, ["Note(\"Swapping the hue.\")", "Tool(\"edit_patch\")"]);
    }

    #[test]
    fn a_broken_tool_input_is_recorded_not_guessed() {
        let broken = TOOL_TURN.replace("\"partial_json\":\"]}\"", "\"partial_json\":\"\"");
        let r = run(&broken).0.unwrap();
        assert_eq!(r.content[1]["input"], json!({}));
        assert_eq!(r.invalid_inputs["toolu_1"], "{\"ops\": [");
    }

    #[test]
    fn a_tool_input_that_is_not_an_object_is_invalid() {
        let r = run(&TOOL_TURN.replace("{\\\"ops\\\": [", "[").replace("\"partial_json\":\"]}\"", "\"partial_json\":\"]\"")).0.unwrap();
        assert_eq!(r.invalid_inputs["toolu_1"], "[]");
    }

    #[test]
    fn a_refusal_carries_its_category() {
        let s = TOOL_TURN.replace(
            "{\"stop_reason\":\"tool_use\"}",
            "{\"stop_reason\":\"refusal\",\"stop_details\":{\"category\":\"cyber\"}}",
        );
        assert_eq!(run(&s).0.unwrap().stop, Stop::Refusal { category: Some("cyber".into()) });
    }

    #[test]
    fn an_error_event_or_a_cut_stream_fails_the_turn() {
        let overloaded = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n";
        assert_eq!(run(overloaded).0.unwrap_err(), "overloaded_error: Overloaded");
        let cut = &TOOL_TURN[..TOOL_TURN.find("event: message_stop").unwrap()];
        assert!(run(cut).0.unwrap_err().contains("ended before"));
    }

    #[test]
    fn the_declined_models_thinking_and_calls_are_not_echoed() {
        let content = vec![
            json!({ "type": "thinking", "thinking": "", "signature": "a" }),
            json!({ "type": "text", "text": "Partial" }),
            json!({ "type": "tool_use", "id": "t0", "name": "x", "input": {} }),
            json!({ "type": "fallback", "from": { "model": "a" }, "to": { "model": "b" } }),
            json!({ "type": "thinking", "thinking": "", "signature": "b" }),
            json!({ "type": "tool_use", "id": "t1", "name": "y", "input": {} }),
        ];
        let kept: Vec<String> = echoable(content).iter().map(|b| b["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(kept, ["text", "fallback", "thinking", "tool_use"]);
    }
}
