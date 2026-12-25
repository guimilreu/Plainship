//! The three ways to talk to a model: Messages of Anthropic, Responses of
//! OpenAI, and the chat completions that everybody else understands.
//!
//! OpenAI has its own because its current models do not take tools through chat
//! completions.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{provider::Failure, tools::Tool};

/// Enough for a long answer and the thinking before it.
const MAX_OUTPUT: i64 = 16_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Anthropic,
    Responses,
    Chat,
}

/// What was said so far, the same for every protocol.
#[derive(Debug, Clone, PartialEq)]
pub enum Message {
    User(String),
    Model(Step),
    /// One for each call of the step before, in the same order.
    Answers(Vec<ToolAnswer>),
}

/// One answer of the model: words, requests, or both.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub text: String,
    pub calls: Vec<ToolCall>,
    /// What the provider wants back untouched, like signed thinking.
    pub raw: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Text instead of an object when the model wrote something else.
    pub input: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolAnswer {
    pub id: String,
    pub text: String,
    pub failed: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Without what came from a cache or went into one.
    pub input: i64,
    pub cached: i64,
    pub written: i64,
    pub output: i64,
    /// In dollars, from the few that say it.
    pub cost: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Done,
    Tools,
    /// It reached the longest answer allowed.
    Length,
    Refused,
}

#[derive(Debug, PartialEq)]
pub struct Reply {
    pub step: Step,
    pub usage: Usage,
    pub end: End,
}

pub struct Prompt<'a> {
    pub model: &'a str,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [&'a Tool],
    /// Whether to ask for the usage and to limit the answer. Not every server
    /// that copies this API knows both.
    pub ask_usage: bool,
    pub limit: bool,
}

impl ToolCall {
    fn object(&self) -> Value {
        if self.input.is_object() {
            self.input.clone()
        } else {
            json!({})
        }
    }
}

impl Prompt<'_> {
    pub fn body(&self, protocol: Protocol) -> Value {
        match protocol {
            Protocol::Anthropic => self.anthropic(),
            Protocol::Responses => self.responses(),
            Protocol::Chat => self.chat(),
        }
    }

    fn anthropic(&self) -> Value {
        let messages: Vec<_> = self
            .messages
            .iter()
            .map(|message| match message {
                Message::User(text) => json!({ "role": "user", "content": text }),
                Message::Model(Step { raw: Some(raw), .. }) => {
                    json!({ "role": "assistant", "content": raw })
                }
                Message::Model(step) => {
                    let mut content = Vec::new();
                    if !step.text.is_empty() {
                        content.push(json!({ "type": "text", "text": step.text }));
                    }
                    content.extend(step.calls.iter().map(|call| {
                        json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": call.object(),
                        })
                    }));
                    json!({ "role": "assistant", "content": content })
                }
                Message::Answers(answers) => {
                    let content: Vec<_> = answers
                        .iter()
                        .map(|answer| {
                            json!({
                                "type": "tool_result",
                                "tool_use_id": answer.id,
                                "content": answer.text,
                                "is_error": answer.failed,
                            })
                        })
                        .collect();
                    json!({ "role": "user", "content": content })
                }
            })
            .collect();
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.about,
                    "input_schema": tool.schema(),
                })
            })
            .collect();
        json!({
            "model": self.model,
            "max_tokens": MAX_OUTPUT,
            "stream": true,
            "system": self.system,
            "messages": messages,
            "tools": tools,
            // Everything so far is read again at each step.
            "cache_control": { "type": "ephemeral" },
        })
    }

    fn responses(&self) -> Value {
        let mut input = Vec::new();
        for message in self.messages {
            match message {
                Message::User(text) => input.push(json!({ "role": "user", "content": text })),
                Message::Model(Step {
                    raw: Some(Value::Array(items)),
                    ..
                }) => input.extend(items.iter().cloned()),
                Message::Model(step) => {
                    if !step.text.is_empty() {
                        input.push(json!({ "role": "assistant", "content": step.text }));
                    }
                    input.extend(step.calls.iter().map(|call| {
                        json!({
                            "type": "function_call",
                            "call_id": call.id,
                            "name": call.name,
                            "arguments": call.object().to_string(),
                        })
                    }));
                }
                Message::Answers(answers) => input.extend(answers.iter().map(|answer| {
                    json!({
                        "type": "function_call_output",
                        "call_id": answer.id,
                        "output": answer.text,
                    })
                })),
            }
        }
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.about,
                    "parameters": tool.schema(),
                    // It would need every field to be required.
                    "strict": false,
                })
            })
            .collect();
        json!({
            "model": self.model,
            "instructions": self.system,
            "input": input,
            "tools": tools,
            "max_output_tokens": MAX_OUTPUT,
            "stream": true,
            "store": false,
        })
    }

    fn chat(&self) -> Value {
        let mut messages = vec![json!({ "role": "system", "content": self.system })];
        for message in self.messages {
            match message {
                Message::User(text) => messages.push(json!({ "role": "user", "content": text })),
                Message::Model(step) => messages.push(chat_step(step)),
                Message::Answers(answers) => messages.extend(answers.iter().map(|answer| {
                    json!({ "role": "tool", "tool_call_id": answer.id, "content": answer.text })
                })),
            }
        }
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.about,
                        "parameters": tool.schema(),
                    },
                })
            })
            .collect();
        let mut body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "stream": true,
        });
        if self.ask_usage {
            body["stream_options"] = json!({ "include_usage": true });
        }
        if self.limit {
            body["max_tokens"] = MAX_OUTPUT.into();
        }
        body
    }
}

fn chat_step(step: &Step) -> Value {
    let raw = step.raw.as_ref();
    let calls: Vec<_> = step
        .calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let mut value = json!({
                "id": call.id,
                "type": "function",
                "function": { "name": call.name, "arguments": call.object().to_string() },
            });
            let extra = raw.map_or(&Value::Null, |raw| &raw["calls"][index]);
            if !extra.is_null() {
                value["extra_content"] = extra.clone();
            }
            value
        })
        .collect();
    let mut message = json!({ "role": "assistant", "content": step.text });
    if !calls.is_empty() {
        message["tool_calls"] = calls.into();
    }
    for name in ["reasoning_content", "reasoning_details"] {
        if let Some(value) = raw.and_then(|raw| raw.get(name)) {
            message[name] = value.clone();
        }
    }
    message
}

/// Puts an answer together from the events of a stream.
pub struct Reader {
    protocol: Protocol,
    text: String,
    calls: BTreeMap<usize, Partial>,
    /// Blocks of Anthropic or items of OpenAI, as they came.
    raw: BTreeMap<usize, Value>,
    reasoning: String,
    details: Vec<Value>,
    usage: Usage,
    end: Option<End>,
}

#[derive(Default)]
struct Partial {
    id: String,
    name: String,
    input: String,
    extra: Value,
}

impl Reader {
    pub fn new(protocol: Protocol) -> Self {
        Self {
            protocol,
            text: String::new(),
            calls: BTreeMap::new(),
            raw: BTreeMap::new(),
            reasoning: String::new(),
            details: Vec::new(),
            usage: Usage::default(),
            end: None,
        }
    }

    /// What is known when the answer stops in the middle.
    pub fn usage(&self) -> Usage {
        self.usage
    }

    /// Takes the data of one event, and returns the new words in it.
    pub fn event(&mut self, data: &str) -> Result<String, Failure> {
        // How chat completions end. The others say it in an event.
        if data == "[DONE]" {
            return Ok(String::new());
        }
        let event: Value = serde_json::from_str(data)
            .map_err(|_| Failure::broken("The provider sent something that is not JSON."))?;
        let before = self.text.len();
        match self.protocol {
            Protocol::Anthropic => self.anthropic(&event)?,
            Protocol::Responses => self.responses(&event)?,
            Protocol::Chat => self.chat(&event)?,
        }
        Ok(self.text[before..].to_owned())
    }

    fn anthropic(&mut self, event: &Value) -> Result<(), Failure> {
        let index = event["index"].as_u64().unwrap_or_default() as usize;
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let usage = &event["message"]["usage"];
                self.usage.input = tokens(&usage["input_tokens"]);
                self.usage.cached = tokens(&usage["cache_read_input_tokens"]);
                self.usage.written = tokens(&usage["cache_creation_input_tokens"]);
                self.usage.output = tokens(&usage["output_tokens"]);
            }
            "content_block_start" => {
                let block = &event["content_block"];
                self.text += block["text"].as_str().unwrap_or_default();
                if block["type"] == "tool_use" {
                    self.calls.insert(
                        index,
                        Partial {
                            id: owned(&block["id"]),
                            name: owned(&block["name"]),
                            ..Partial::default()
                        },
                    );
                }
                self.raw.insert(index, block.clone());
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                let block = self.raw.entry(index).or_default();
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        self.text += delta["text"].as_str().unwrap_or_default();
                        append(block, "text", &delta["text"]);
                    }
                    "thinking_delta" => append(block, "thinking", &delta["thinking"]),
                    "signature_delta" => append(block, "signature", &delta["signature"]),
                    "input_json_delta" => {
                        if let Some(call) = self.calls.get_mut(&index) {
                            call.input += delta["partial_json"].as_str().unwrap_or_default();
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let (Some(call), Some(block)) =
                    (self.calls.get(&index), self.raw.get_mut(&index))
                {
                    let input = parse(&call.input);
                    block["input"] = if input.is_object() { input } else { json!({}) };
                }
            }
            "message_delta" => {
                self.usage.output = tokens(&event["usage"]["output_tokens"]);
                self.end = Some(match event["delta"]["stop_reason"].as_str() {
                    Some("tool_use") => End::Tools,
                    Some("max_tokens" | "model_context_window_exceeded") => End::Length,
                    Some("refusal") => End::Refused,
                    _ => End::Done,
                });
            }
            "error" => return Err(Failure::from_event(&event["error"])),
            _ => {}
        }
        Ok(())
    }

    fn responses(&mut self, event: &Value) -> Result<(), Failure> {
        let kind = event["type"].as_str().unwrap_or_default();
        match kind {
            "response.output_text.delta" | "response.refusal.delta" => {
                self.text += event["delta"].as_str().unwrap_or_default();
            }
            "response.output_item.done" => {
                let index = event["output_index"].as_u64().unwrap_or_default() as usize;
                let item = &event["item"];
                if item["type"] == "function_call" {
                    self.calls.insert(
                        index,
                        Partial {
                            id: owned(&item["call_id"]),
                            name: owned(&item["name"]),
                            input: owned(&item["arguments"]),
                            extra: Value::Null,
                        },
                    );
                }
                self.raw.insert(index, item.clone());
            }
            "response.completed" | "response.incomplete" => {
                let response = &event["response"];
                self.count(&response["usage"], "input_tokens", "output_tokens");
                self.end = Some(if kind == "response.completed" {
                    End::Done
                } else if response["incomplete_details"]["reason"] == "content_filter" {
                    End::Refused
                } else {
                    End::Length
                });
            }
            "response.failed" => return Err(Failure::from_event(&event["response"]["error"])),
            "error" if event["error"].is_object() => {
                return Err(Failure::from_event(&event["error"]));
            }
            "error" => return Err(Failure::from_event(event)),
            _ => {}
        }
        Ok(())
    }

    fn chat(&mut self, event: &Value) -> Result<(), Failure> {
        if !event["error"].is_null() {
            return Err(Failure::from_event(&event["error"]));
        }
        if event["usage"].is_object() {
            self.count(&event["usage"], "prompt_tokens", "completion_tokens");
        }
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        match &delta["content"] {
            Value::String(text) => self.text += text,
            // Mistral sends thinking and text as parts.
            Value::Array(parts) => {
                for part in parts {
                    if part["type"] == "text" {
                        self.text += part["text"].as_str().unwrap_or_default();
                    }
                }
            }
            _ => {}
        }
        self.reasoning += delta["reasoning_content"].as_str().unwrap_or_default();
        for detail in delta["reasoning_details"].as_array().into_iter().flatten() {
            self.add_detail(detail);
        }
        for call in delta["tool_calls"].as_array().into_iter().flatten() {
            self.add_call(call);
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.end = Some(match reason {
                "length" => End::Length,
                "content_filter" => End::Refused,
                "error" => return Err(Failure::broken("The provider stopped in the middle.")),
                _ => End::Done,
            });
        }
        Ok(())
    }

    fn add_call(&mut self, call: &Value) {
        let id = call["id"].as_str().unwrap_or_default();
        // Some servers send whole calls and no index.
        let index = call["index"].as_u64().map_or_else(
            || {
                let known = self.calls.iter().find(|(_, known)| known.id == id);
                known.map_or(self.calls.len(), |(index, _)| *index)
            },
            |index| index as usize,
        );
        let partial = self.calls.entry(index).or_default();
        if !id.is_empty() {
            partial.id = id.to_owned();
        }
        let function = &call["function"];
        if let Some(name) = function["name"].as_str().filter(|name| !name.is_empty()) {
            partial.name = name.to_owned();
        }
        match &function["arguments"] {
            Value::String(part) => partial.input += part,
            Value::Null => {}
            whole => partial.input = whole.to_string(),
        }
        if !call["extra_content"].is_null() {
            partial.extra = call["extra_content"].clone();
        }
    }

    /// OpenRouter sends each block of reasoning in pieces with the same index.
    fn add_detail(&mut self, detail: &Value) {
        let known = self.details.iter_mut().find(|known| {
            !detail["index"].is_null()
                && known["index"] == detail["index"]
                && known["type"] == detail["type"]
        });
        let (Some(known), Some(fields)) = (known, detail.as_object()) else {
            self.details.push(detail.clone());
            return;
        };
        for (name, value) in fields {
            if ["text", "summary", "data"].contains(&name.as_str()) {
                append(known, name, value);
            } else if !value.is_null() {
                known[name] = value.clone();
            }
        }
    }

    fn count(&mut self, usage: &Value, input: &str, output: &str) {
        let details = &usage[format!("{input}_details")];
        let whole = tokens(&usage[input]);
        let cached = tokens(&details["cached_tokens"]).min(whole);
        let written = tokens(&details["cache_write_tokens"]).min(whole - cached);
        self.usage = Usage {
            input: whole - cached - written,
            cached,
            written,
            // Some count the thinking only in the total, and all charge for it.
            output: tokens(&usage[output]).max(tokens(&usage["total_tokens"]) - whole),
            cost: usage["cost"].as_f64(),
        };
    }

    pub fn finish(self) -> Result<Reply, Failure> {
        let Some(mut end) = self.end else {
            return Err(Failure::broken(
                "The connection ended in the middle of the answer.",
            ));
        };
        // Half a request must not run.
        let calls: Vec<_> = if end == End::Done || end == End::Tools {
            self.calls.into_values().collect()
        } else {
            Vec::new()
        };
        if end == End::Done && !calls.is_empty() {
            end = End::Tools;
        } else if end == End::Tools && calls.is_empty() {
            end = End::Done;
        }
        let raw = match self.protocol {
            Protocol::Chat => {
                let extras: Vec<_> = calls.iter().map(|call| call.extra.clone()).collect();
                let mut raw = json!({});
                if extras.iter().any(|extra| !extra.is_null()) {
                    raw["calls"] = extras.into();
                }
                if !self.reasoning.is_empty() {
                    raw["reasoning_content"] = self.reasoning.into();
                }
                if !self.details.is_empty() {
                    raw["reasoning_details"] = self.details.into();
                }
                Some(raw).filter(|raw| raw.as_object().is_some_and(|raw| !raw.is_empty()))
            }
            // Only whole answers can be sent back as they are.
            _ if matches!(end, End::Length | End::Refused) => None,
            _ => Some(self.raw.into_values().collect()),
        };
        let calls = calls
            .into_iter()
            .enumerate()
            .map(|(index, call)| ToolCall {
                id: if call.id.is_empty() {
                    format!("call{index:05}")
                } else {
                    call.id
                },
                name: call.name,
                input: parse(&call.input),
            })
            .collect();
        Ok(Reply {
            step: Step {
                text: self.text,
                calls,
                raw,
            },
            usage: self.usage,
            end,
        })
    }
}

/// A tool without fields can come with nothing at all.
fn parse(input: &str) -> Value {
    if input.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(input).unwrap_or_else(|_| input.into())
}

fn tokens(value: &Value) -> i64 {
    value.as_i64().unwrap_or_default().max(0)
}

fn owned(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

fn append(block: &mut Value, name: &str, more: &Value) {
    let text = block[name].as_str().unwrap_or_default().to_owned();
    block[name] = (text + more.as_str().unwrap_or_default()).into();
}

/// Cuts a stream into the data of its events.
#[derive(Default)]
pub struct Events {
    pending: Vec<u8>,
    data: String,
}

impl Events {
    /// More than any answer has, so a broken server cannot fill the memory.
    const MAX_EVENT: usize = 4 * 1024 * 1024;

    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<String>, Failure> {
        self.pending.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(length) = self.pending[start..].iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.pending[start..start + length]);
            let line = line.trim_end_matches('\r');
            start += length + 1;
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(std::mem::take(&mut self.data));
                }
            } else if let Some(data) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data += data.strip_prefix(' ').unwrap_or(data);
            }
        }
        self.pending.drain(..start);
        if self.pending.len() + self.data.len() > Self::MAX_EVENT {
            return Err(Failure::broken("The provider sent too much at once."));
        }
        Ok(events)
    }

    /// The last event, when nobody sent the empty line after it.
    pub fn end(mut self) -> Result<Vec<String>, Failure> {
        self.push(b"\n\n")
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tools, *};

    fn read(protocol: Protocol, events: &[Value]) -> Result<(String, Reply), Failure> {
        let mut reader = Reader::new(protocol);
        let mut words = String::new();
        for event in events {
            words += &reader.event(&event.to_string())?;
        }
        Ok((words, reader.finish()?))
    }

    fn prompt(messages: &[Message]) -> Prompt<'_> {
        Prompt {
            model: "m",
            system: "s",
            messages,
            tools: &[],
            ask_usage: true,
            limit: true,
        }
    }

    #[test]
    fn events_survive_any_cut() {
        let stream =
            "event: a\r\ndata: {\"a\":\"é\"}\r\n\r\n: ping\n\ndata: 1\ndata: 2\n\ndata: last";
        let mut found = Vec::new();
        let mut events = Events::default();
        for byte in stream.as_bytes() {
            found.extend(events.push(&[*byte]).unwrap());
        }
        found.extend(events.end().unwrap());
        assert_eq!(found, ["{\"a\":\"é\"}", "1\n2", "last"]);
    }

    #[test]
    fn anthropic_thinking_goes_back_as_it_came() {
        let (words, reply) = read(
            Protocol::Anthropic,
            &[
                json!({ "type": "message_start", "message": { "usage": {
                    "input_tokens": 10, "cache_read_input_tokens": 5,
                    "cache_creation_input_tokens": 7, "output_tokens": 1 } } }),
                json!({ "type": "content_block_start", "index": 0,
                    "content_block": { "type": "thinking", "thinking": "", "signature": "" } }),
                json!({ "type": "content_block_delta", "index": 0,
                    "delta": { "type": "signature_delta", "signature": "abc" } }),
                json!({ "type": "content_block_stop", "index": 0 }),
                json!({ "type": "content_block_start", "index": 1,
                    "content_block": { "type": "text", "text": "" } }),
                json!({ "type": "content_block_delta", "index": 1,
                    "delta": { "type": "text_delta", "text": "Let me " } }),
                json!({ "type": "ping" }),
                json!({ "type": "content_block_delta", "index": 1,
                    "delta": { "type": "text_delta", "text": "look." } }),
                json!({ "type": "content_block_start", "index": 2, "content_block": {
                    "type": "tool_use", "id": "t1", "name": "show_app", "input": {} } }),
                json!({ "type": "content_block_delta", "index": 2,
                    "delta": { "type": "input_json_delta", "partial_json": "{\"name\":" } }),
                json!({ "type": "content_block_delta", "index": 2,
                    "delta": { "type": "input_json_delta", "partial_json": "\"shop\"}" } }),
                json!({ "type": "content_block_stop", "index": 2 }),
                json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" },
                    "usage": { "output_tokens": 30 } }),
                json!({ "type": "message_stop" }),
            ],
        )
        .unwrap();
        assert_eq!(words, "Let me look.");
        assert_eq!(reply.end, End::Tools);
        assert_eq!(
            reply.usage,
            Usage {
                input: 10,
                cached: 5,
                written: 7,
                output: 30,
                cost: None
            }
        );
        assert_eq!(reply.step.calls[0].input, json!({ "name": "shop" }));
        let messages = [
            Message::User("hi".into()),
            Message::Model(reply.step),
            Message::Answers(vec![ToolAnswer {
                id: "t1".into(),
                text: "ok".into(),
                failed: false,
            }]),
        ];
        let body = prompt(&messages).body(Protocol::Anthropic);
        assert_eq!(
            body["messages"][1]["content"],
            json!([
                { "type": "thinking", "thinking": "", "signature": "abc" },
                { "type": "text", "text": "Let me look." },
                { "type": "tool_use", "id": "t1", "name": "show_app", "input": { "name": "shop" } },
            ])
        );
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "t1");
    }

    #[test]
    fn openai_items_go_back_as_they_came() {
        let reasoning = json!({ "type": "reasoning", "id": "r", "encrypted_content": "x" });
        let call = json!({ "type": "function_call", "id": "f", "call_id": "c", "name": "list_apps",
            "arguments": "{}" });
        let (_, reply) = read(
            Protocol::Responses,
            &[
                json!({ "type": "response.created" }),
                json!({ "type": "response.output_item.done", "output_index": 0, "item": reasoning }),
                json!({ "type": "response.output_item.done", "output_index": 1, "item": call }),
                json!({ "type": "response.completed", "response": { "usage": {
                    "input_tokens": 100, "input_tokens_details": { "cached_tokens": 40 },
                    "output_tokens": 9, "total_tokens": 109 } } }),
            ],
        )
        .unwrap();
        assert_eq!(reply.end, End::Tools);
        assert_eq!((reply.usage.input, reply.usage.cached), (60, 40));
        assert_eq!(reply.step.calls[0].id, "c");
        let messages = [Message::Model(reply.step)];
        let body = prompt(&messages).body(Protocol::Responses);
        assert_eq!(body["input"], json!([reasoning, call]));
        assert_eq!(body["store"], false);
    }

    #[test]
    fn chat_calls_come_in_pieces_or_whole() {
        let chunk = |delta: Value, reason: Value| json!({ "choices": [{ "delta": delta, "finish_reason": reason }] });
        let (_, reply) = read(
            Protocol::Chat,
            &[
                chunk(json!({ "reasoning_content": "hm" }), Value::Null),
                chunk(
                    json!({ "tool_calls": [{ "index": 0, "id": "a", "function": {
                        "name": "show_app", "arguments": "" } }] }),
                    Value::Null,
                ),
                chunk(
                    json!({ "tool_calls": [{ "index": 0, "function": {
                        "arguments": "{\"name\":\"shop\"}" } }] }),
                    Value::Null,
                ),
                chunk(json!({}), "tool_calls".into()),
                json!({ "choices": [], "usage": { "prompt_tokens": 10, "completion_tokens": 5,
                    "total_tokens": 25, "cost": 0.5 } }),
            ],
        )
        .unwrap();
        assert_eq!(reply.step.calls[0].input, json!({ "name": "shop" }));
        // Ten of them were for thinking.
        assert_eq!((reply.usage.output, reply.usage.cost), (15, Some(0.5)));
        let messages = [Message::Model(reply.step)];
        let body = prompt(&messages).body(Protocol::Chat);
        assert_eq!(body["messages"][1]["reasoning_content"], "hm");

        // Like Gemini, with a signature that has to come back.
        let signed = json!({ "google": { "thought_signature": "sig" } });
        let (_, reply) = read(
            Protocol::Chat,
            &[chunk(
                json!({ "tool_calls": [
                    { "id": "a", "function": { "name": "x", "arguments": "{}" }, "extra_content": signed },
                    { "id": "b", "function": { "name": "y", "arguments": {} } },
                ] }),
                "stop".into(),
            )],
        )
        .unwrap();
        assert_eq!((reply.end, reply.step.calls.len()), (End::Tools, 2));
        let messages = [Message::Model(reply.step)];
        let body = prompt(&messages).body(Protocol::Chat);
        assert_eq!(
            body["messages"][1]["tool_calls"][0]["extra_content"],
            signed
        );
        assert!(body["messages"][1]["tool_calls"][1]["extra_content"].is_null());
    }

    #[test]
    fn half_an_answer_never_runs_anything() {
        let call = json!({ "tool_calls": [{ "index": 0, "id": "a", "function": {
            "name": "restart_app", "arguments": "{\"name\":\"sh" } }] });
        let started = json!({ "choices": [{ "delta": call }] });
        assert!(read(Protocol::Chat, std::slice::from_ref(&started)).is_err());
        let ended = json!({ "choices": [{ "delta": {}, "finish_reason": "length" }] });
        let (_, reply) = read(Protocol::Chat, &[started, ended]).unwrap();
        assert_eq!((reply.end, reply.step.calls.len()), (End::Length, 0));
    }

    #[test]
    fn every_tool_is_described_for_every_protocol() {
        let all: Vec<_> = tools::TOOLS.iter().collect();
        let prompt = Prompt {
            tools: &all,
            ..prompt(&[])
        };
        for (protocol, place) in [
            (Protocol::Anthropic, "/tools/0/input_schema/type"),
            (Protocol::Responses, "/tools/0/parameters/type"),
            (Protocol::Chat, "/tools/0/function/parameters/type"),
        ] {
            let body = prompt.body(protocol);
            assert_eq!(body.pointer(place).unwrap(), "object");
            assert_eq!(body["tools"].as_array().unwrap().len(), all.len());
        }
    }
}
