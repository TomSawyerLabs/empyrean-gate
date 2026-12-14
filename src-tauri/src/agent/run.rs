//! The agent loop: send the conversation, run the tools the model asks
//! for, send their results, until it answers or something stops it.
//!
//! The conversation only ever grows (thinking blocks are checked against
//! the conversation that produced them, and an unchanged prefix is what the
//! prompt cache reads). Whatever stops a request (Stop, the cost cap, the
//! turn limit) still answers every tool call it left open, so the next
//! request is valid; a request the model declines or cuts off is taken back
//! out whole, so a bad turn never sits in the history.

use super::model::{AgentModel, Effort, Event, Request, Stop, Usage};
use super::tools::{Host, Toolbox};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

/// Model turns one request may take (each tool round is one).
pub const MAX_TURNS: usize = 40;

/// How often a model turn in flight looks for Stop.
const STOP_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// What the operator's panel hears while a request runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Text(String),
    Note(String),
    /// A tool is about to run.
    Tool(String),
    /// It ran: its name, and whether it worked.
    ToolDone { name: String, ok: bool },
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ending {
    /// It answered.
    Done,
    /// The operator pressed Stop.
    Stopped,
    /// It reached the cost cap.
    Capped,
    /// It took `MAX_TURNS` turns.
    TooLong,
    /// It declined (a safety classifier, on every model in the chain).
    Declined { category: Option<String> },
    /// It ran out of room in one turn.
    CutOff,
    /// The model could not be reached or said something unreadable.
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub ending: Ending,
    /// What it said at the end (its last text), for the panel.
    pub reply: String,
    pub usage: Usage,
}

/// One agent's conversation (its system prompt is the toolbox's guide,
/// fixed for the session).
#[derive(Default)]
pub struct Conversation {
    pub messages: Vec<Value>,
}

impl Conversation {
    /// Add the operator's words. If the last message is the operator's
    /// (tool results a stopped request left), the words join it: the API
    /// takes alternating turns.
    fn ask(&mut self, prompt: &str) {
        let block = json!({ "type": "text", "text": prompt });
        if let Some(last) = self.messages.last_mut()
            && last["role"] == "user"
            && let Some(content) = last["content"].as_array_mut()
        {
            content.push(block);
            return;
        }
        self.messages.push(json!({ "role": "user", "content": [block] }));
    }
}

fn reply_text(content: &[Value]) -> String {
    content
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("")
}

/// Run one request to its end. `cancel` is checked before each model turn,
/// during it and between tool calls; `max_usd` caps this request's cost.
#[allow(clippy::too_many_arguments)]
pub async fn run<H: Host>(
    model: &dyn AgentModel,
    system: &str,
    tools: &[Value],
    toolbox: &mut Toolbox<H>,
    conversation: &mut Conversation,
    prompt: &str,
    effort: Effort,
    max_usd: f64,
    cancel: &AtomicBool,
    on: &(dyn Fn(Progress) + Send + Sync),
) -> Outcome {
    let start = conversation.messages.len();
    let had_open_results = conversation.messages.last().is_some_and(|m| m["role"] == "user");
    conversation.ask(prompt);
    let mut usage = Usage::default();
    let mut reply = String::new();

    // Take this request back out of the history: what was appended, and the
    // words added to a message that was already there.
    let rewind = |conversation: &mut Conversation| {
        conversation.messages.truncate(start);
        if had_open_results
            && let Some(content) = conversation.messages.last_mut().and_then(|m| m["content"].as_array_mut())
        {
            content.pop();
        }
    };

    for _ in 0..MAX_TURNS {
        if cancel.load(Ordering::SeqCst) {
            return Outcome { ending: Ending::Stopped, reply, usage };
        }
        if usage.usd() >= max_usd {
            return Outcome { ending: Ending::Capped, reply, usage };
        }
        let forward = |e: Event<'_>| match e {
            Event::Text(s) => on(Progress::Text(s.to_string())),
            Event::Note(s) => on(Progress::Note(s.to_string())),
            Event::Tool(_) => {}
        };
        let request = Request { system, tools, messages: &conversation.messages, effort };
        // Stop cuts a turn short too: what it streamed so far is dropped, and
        // the history still ends on the operator's side, so it stays valid.
        let stopped = async {
            while !cancel.load(Ordering::SeqCst) {
                tokio::time::sleep(STOP_POLL).await;
            }
        };
        let sent = tokio::select! {
            // A turn that is already in keeps its place (its calls are
            // answered below), so the history shows what the model did.
            biased;
            sent = model.send(request, &forward) => sent,
            () = stopped => return Outcome { ending: Ending::Stopped, reply, usage },
        };
        let response = match sent {
            Ok(r) => r,
            Err(message) => {
                rewind(conversation);
                return Outcome { ending: Ending::Failed(message), reply, usage };
            }
        };
        usage.add(response.usage);
        match response.stop {
            Stop::Refusal { category } => {
                rewind(conversation);
                return Outcome { ending: Ending::Declined { category }, reply: String::new(), usage };
            }
            Stop::MaxTokens => {
                rewind(conversation);
                return Outcome { ending: Ending::CutOff, reply, usage };
            }
            _ => {}
        }
        let text = reply_text(&response.content);
        if !text.is_empty() {
            reply = text;
        }
        let calls: Vec<(String, String, Value)> = response
            .content
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| {
                (
                    b["id"].as_str().unwrap_or_default().to_string(),
                    b["name"].as_str().unwrap_or_default().to_string(),
                    b["input"].clone(),
                )
            })
            .collect();
        conversation.messages.push(json!({ "role": "assistant", "content": response.content }));

        match response.stop {
            Stop::ToolUse if !calls.is_empty() => {}
            // A long turn paused by the API: send it again to go on.
            Stop::PauseTurn => continue,
            _ => return Outcome { ending: Ending::Done, reply, usage },
        }

        // Every call gets an answer, even when the request stops part-way.
        let mut results = Vec::with_capacity(calls.len());
        let mut stopped = None;
        for (id, name, input) in calls {
            if stopped.is_none() && cancel.load(Ordering::SeqCst) {
                stopped = Some(Ending::Stopped);
            }
            if stopped.is_none() && usage.usd() >= max_usd {
                stopped = Some(Ending::Capped);
            }
            let result = if let Some(ending) = &stopped {
                let why = if *ending == Ending::Stopped { "the operator stopped you" } else { "the cost cap was reached" };
                json!({ "type": "tool_result", "tool_use_id": id, "is_error": true,
                        "content": format!("Not run: {why}.") })
            } else if let Some(raw) = response.invalid_inputs.get(&id) {
                let body = json!({ "INVALID_JSON": raw }).to_string();
                json!({ "type": "tool_result", "tool_use_id": id, "is_error": true, "content": body })
            } else {
                on(Progress::Tool(name.clone()));
                let out = toolbox.call(&name, &input).await;
                on(Progress::ToolDone { name: name.clone(), ok: !out.is_error });
                let mut r = json!({ "type": "tool_result", "tool_use_id": id, "content": out.content });
                if out.is_error {
                    r["is_error"] = json!(true);
                }
                r
            };
            results.push(result);
        }
        conversation.messages.push(json!({ "role": "user", "content": results }));
        if let Some(ending) = stopped {
            return Outcome { ending, reply, usage };
        }
    }
    Outcome { ending: Ending::TooLong, reply, usage }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::model::{BoxFuture, Response};
    use crate::agent::tools::tests::TempHost;
    use parking_lot::Mutex;
    use std::collections::{HashMap, VecDeque};

    /// Plays back canned turns and records each request's messages.
    struct Scripted {
        turns: Mutex<VecDeque<Result<Response, String>>>,
        seen: Mutex<Vec<Vec<Value>>>,
    }

    fn turn(content: Vec<Value>, stop: Stop) -> Result<Response, String> {
        Ok(Response {
            content,
            stop,
            usage: Usage { input: 1000, output: 100, ..Default::default() },
            model: "claude-opus-5-5".into(),
            invalid_inputs: HashMap::new(),
        })
    }

    fn tool_call(id: &str, name: &str, input: Value) -> Value {
        json!({ "type": "tool_use", "id": id, "name": name, "input": input })
    }

    impl Scripted {
        fn new(turns: Vec<Result<Response, String>>) -> Self {
            Self { turns: Mutex::new(turns.into()), seen: Mutex::new(Vec::new()) }
        }
    }

    impl AgentModel for Scripted {
        fn send<'a>(
            &'a self,
            request: Request<'a>,
            on: &'a (dyn Fn(Event<'_>) + Send + Sync),
        ) -> BoxFuture<'a, Result<Response, String>> {
            self.seen.lock().push(request.messages.to_vec());
            let next = self.turns.lock().pop_front().expect("a scripted turn");
            if let Ok(r) = &next {
                for b in &r.content {
                    if let Some(t) = b["text"].as_str() {
                        on(Event::Text(t));
                    }
                }
            }
            Box::pin(async move { next })
        }
    }

    /// A model that never answers.
    struct Silent;

    impl AgentModel for Silent {
        fn send<'a>(
            &'a self,
            _: Request<'a>,
            _: &'a (dyn Fn(Event<'_>) + Send + Sync),
        ) -> BoxFuture<'a, Result<Response, String>> {
            Box::pin(std::future::pending())
        }
    }

    #[tokio::test]
    async fn stop_cuts_a_turn_in_flight() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            flag.store(true, Ordering::SeqCst);
        });
        let mut toolbox = Toolbox::new(TempHost::new());
        let mut conv = Conversation::default();
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            run(&Silent, "system", &[], &mut toolbox, &mut conv, "go", Effort::Low, 5.0, &cancel, &|_| {}),
        )
        .await
        .expect("Stop ends the request");
        assert_eq!(out.ending, Ending::Stopped);
        assert_eq!(conv.messages.last().unwrap()["role"], "user");
    }

    async fn go(model: &Scripted, conv: &mut Conversation, prompt: &str, cancel: &AtomicBool, max_usd: f64) -> Outcome {
        let mut toolbox = Toolbox::new(TempHost::new());
        let tools = crate::agent::tools::definitions();
        run(model, "system", &tools, &mut toolbox, conv, prompt, Effort::Low, max_usd, cancel, &|_| {}).await
    }

    #[tokio::test]
    async fn tools_run_and_their_results_go_back_in_order() {
        let name = empyrean_patch::presets::presets()[0].name.clone();
        let model = Scripted::new(vec![
            turn(
                vec![
                    json!({ "type": "thinking", "thinking": "", "signature": "s1" }),
                    tool_call("t1", "list_presets", json!({})),
                    tool_call("t2", "open_preset", json!({ "name": name })),
                ],
                Stop::ToolUse,
            ),
            turn(vec![json!({ "type": "text", "text": "It's on." })], Stop::EndTurn),
        ]);
        let mut conv = Conversation::default();
        let out = go(&model, &mut conv, "make it red", &AtomicBool::new(false), 5.0).await;
        assert_eq!(out.ending, Ending::Done);
        assert_eq!(out.reply, "It's on.");
        assert_eq!(out.usage.input, 2000);
        let m = &conv.messages;
        assert_eq!(m.len(), 4);
        assert_eq!(m[1]["content"][0]["signature"], "s1", "thinking goes back untouched");
        assert_eq!(m[2]["content"][0]["tool_use_id"], "t1");
        assert_eq!(m[2]["content"][1]["tool_use_id"], "t2");
        assert!(m[2]["content"][1].get("is_error").is_none());
        // The second request carried the first's history unchanged.
        let seen = model.seen.lock();
        assert_eq!(seen[1][..2], m[..2]);
    }

    #[tokio::test]
    async fn an_invalid_tool_input_is_answered_not_run() {
        let mut bad = turn(vec![tool_call("t1", "edit_patch", json!({}))], Stop::ToolUse).unwrap();
        bad.invalid_inputs.insert("t1".into(), "{\"ops\": [".into());
        let model = Scripted::new(vec![Ok(bad), turn(vec![json!({ "type": "text", "text": "retrying" })], Stop::EndTurn)]);
        let mut conv = Conversation::default();
        go(&model, &mut conv, "x", &AtomicBool::new(false), 5.0).await;
        let r = &conv.messages[2]["content"][0];
        assert_eq!(r["is_error"], true);
        let body: Value = serde_json::from_str(r["content"].as_str().unwrap()).unwrap();
        assert_eq!(body["INVALID_JSON"], "{\"ops\": [");
    }

    #[tokio::test]
    async fn a_declined_or_cut_off_request_leaves_no_trace() {
        let model = Scripted::new(vec![
            turn(vec![json!({ "type": "text", "text": "first" })], Stop::EndTurn),
            turn(vec![json!({ "type": "text", "text": "partial" })], Stop::Refusal { category: Some("cyber".into()) }),
            turn(vec![tool_call("t1", "list_presets", json!({}))], Stop::MaxTokens),
        ]);
        let mut conv = Conversation::default();
        let cancel = AtomicBool::new(false);
        go(&model, &mut conv, "one", &cancel, 5.0).await;
        let before = conv.messages.clone();
        let declined = go(&model, &mut conv, "two", &cancel, 5.0).await;
        assert_eq!(declined.ending, Ending::Declined { category: Some("cyber".into()) });
        assert_eq!(conv.messages, before);
        assert_eq!(go(&model, &mut conv, "three", &cancel, 5.0).await.ending, Ending::CutOff);
        assert_eq!(conv.messages, before);
    }

    #[tokio::test]
    async fn stop_answers_the_open_calls_and_the_next_words_join_them() {
        let model = Scripted::new(vec![
            turn(vec![tool_call("t1", "list_presets", json!({}))], Stop::ToolUse),
            turn(vec![json!({ "type": "text", "text": "ok" })], Stop::EndTurn),
        ]);
        let mut conv = Conversation::default();
        // Stop lands while the first turn streams: its call is answered, not run.
        struct StopAfterFirst<'a>(&'a Scripted, &'a AtomicBool);
        impl AgentModel for StopAfterFirst<'_> {
            fn send<'a>(
                &'a self,
                r: Request<'a>,
                on: &'a (dyn Fn(Event<'_>) + Send + Sync),
            ) -> BoxFuture<'a, Result<Response, String>> {
                self.1.store(true, Ordering::SeqCst);
                self.0.send(r, on)
            }
        }
        let cancel = AtomicBool::new(false);
        let stopping = StopAfterFirst(&model, &cancel);
        let mut toolbox = Toolbox::new(TempHost::new());
        let tools = crate::agent::tools::definitions();
        let out = run(&stopping, "s", &tools, &mut toolbox, &mut conv, "go", Effort::Low, 5.0, &cancel, &|_| {}).await;
        assert_eq!(out.ending, Ending::Stopped);
        assert_eq!(conv.messages[2]["content"][0]["is_error"], true);

        cancel.store(false, Ordering::SeqCst);
        let out = go(&model, &mut conv, "carry on", &cancel, 5.0).await;
        assert_eq!(out.ending, Ending::Done);
        let joined = &conv.messages[2]["content"];
        assert_eq!(joined[1]["text"], "carry on", "the words join the stopped request's results");
        assert_eq!(conv.messages.len(), 4);
    }

    #[tokio::test]
    async fn the_cost_cap_stops_it() {
        let model = Scripted::new(vec![
            turn(vec![tool_call("t1", "list_presets", json!({}))], Stop::ToolUse),
            turn(vec![tool_call("t2", "list_presets", json!({}))], Stop::ToolUse),
        ]);
        let mut conv = Conversation::default();
        // One turn costs $0.006; the cap is under that.
        let out = go(&model, &mut conv, "x", &AtomicBool::new(false), 0.005).await;
        assert_eq!(out.ending, Ending::Capped);
        assert_eq!(model.seen.lock().len(), 1);
        assert_eq!(conv.messages.last().unwrap()["content"][0]["is_error"], true);
    }

    #[tokio::test]
    async fn a_failed_request_is_taken_back_out() {
        let model = Scripted::new(vec![Err("Claude API 500: boom".into())]);
        let mut conv = Conversation::default();
        let out = go(&model, &mut conv, "x", &AtomicBool::new(false), 5.0).await;
        assert_eq!(out.ending, Ending::Failed("Claude API 500: boom".into()));
        assert!(conv.messages.is_empty());
    }
}
