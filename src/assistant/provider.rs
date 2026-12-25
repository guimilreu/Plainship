//! The companies that run the models, and the requests to them.

use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::{sleep, timeout};

use super::{
    prices::{self, Price},
    redact::Redactor,
    tools::shorten,
    wire::{Events, Prompt, Protocol, Reader, Reply, Usage},
};
use crate::{
    address,
    error::{Error, Result},
};

/// A model can think for minutes without a word.
const SILENCE: Duration = Duration::from_secs(300);
const TRIES: u32 = 3;
const LONGEST_WAIT: Duration = Duration::from_secs(20);
const MAX_LIST: usize = 8 * 1024 * 1024;

pub struct Provider {
    pub id: &'static str,
    pub name: &'static str,
    /// Empty when the person types it.
    base: &'static str,
    /// Where to get a key.
    pub keys: &'static str,
    protocol: Protocol,
    /// Whether it takes `stream_options`. The others always tell the usage, or
    /// refuse what they do not know.
    ask_usage: bool,
}

pub static PROVIDERS: [Provider; 10] = [
    Provider {
        id: "anthropic",
        name: "Anthropic",
        base: "https://api.anthropic.com/v1",
        keys: "https://platform.claude.com/settings/keys",
        protocol: Protocol::Anthropic,
        ask_usage: false,
    },
    Provider {
        id: "openai",
        name: "OpenAI",
        base: "https://api.openai.com/v1",
        keys: "https://platform.openai.com/api-keys",
        protocol: Protocol::Responses,
        ask_usage: false,
    },
    Provider {
        id: "gemini",
        name: "Google Gemini",
        base: "https://generativelanguage.googleapis.com/v1beta/openai",
        keys: "https://aistudio.google.com/apikey",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
    Provider {
        id: "xai",
        name: "xAI Grok",
        base: "https://api.grok.com/v1",
        keys: "https://console.x.ai",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
    Provider {
        id: "groq",
        name: "Groq",
        base: "https://api.groq.com/openai/v1",
        keys: "https://console.groq.com/keys",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
    Provider {
        id: "openrouter",
        name: "OpenRouter",
        base: "https://openrouter.ai/api/v1",
        keys: "https://openrouter.ai/settings/keys",
        protocol: Protocol::Chat,
        ask_usage: false,
    },
    Provider {
        id: "meta",
        name: "Meta Muse",
        base: "https://api.meta.ai/v1",
        keys: "https://ai.developer.meta.com",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
    Provider {
        id: "mistral",
        name: "Mistral",
        base: "https://api.mistral.ai/v1",
        keys: "https://console.mistral.ai/api-keys",
        protocol: Protocol::Chat,
        ask_usage: false,
    },
    Provider {
        id: "deepseek",
        name: "DeepSeek",
        base: "https://api.deepseek.com",
        keys: "https://platform.deepseek.com/api_keys",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
    Provider {
        id: "other",
        name: "Other",
        base: "",
        keys: "",
        protocol: Protocol::Chat,
        ask_usage: true,
    },
];

/// Who answers, and what the person allows. It is stored sealed.
#[derive(Clone, Serialize, Deserialize)]
pub struct Connection {
    pub provider: String,
    /// Only for the provider called other.
    pub address: Option<String>,
    /// Servers in the local network often have none.
    pub key: Option<String>,
    pub model: String,
    /// Dollars in a month.
    pub limit: Option<f64>,
    /// What the person says that it costs, when nobody else does.
    pub price: Option<Price>,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub price: Option<Price>,
    pub suggested: bool,
}

/// Why there is no answer, in words for the person.
#[derive(Debug, PartialEq)]
pub struct Failure {
    pub message: String,
    /// Whether the same request can work in a moment.
    again: bool,
    after: Option<Duration>,
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            again: false,
            after: None,
        }
    }

    /// The connection had a problem, and not the request.
    pub fn broken(message: &str) -> Self {
        Self {
            again: true,
            ..Self::new(message)
        }
    }

    /// Problems can also come in the middle of an answer that started well.
    pub fn from_event(error: &Value) -> Self {
        let code = error["type"].as_str().unwrap_or_default().to_owned()
            + " "
            + &error["code"].to_string();
        let status = match error["code"]
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
        {
            Some(status) => status,
            None if code.contains("overloaded") => 529,
            None if code.contains("rate_limit") => 429,
            None if code.contains("server_error") || code.contains("api_error") => 500,
            None => 400,
        };
        Self::explain(status, &code, &message_in(error))
    }

    fn explain(status: u16, code: &str, message: &str) -> Self {
        let words = format!("{code} {message}").to_lowercase();
        let says = |parts: &[&str]| parts.iter().any(|part| words.contains(part));
        let quota = [
            "insufficient_quota",
            "credit",
            "billing",
            "spend_limit",
            "insufficient balance",
        ];
        match status {
            401 | 403 if !says(&quota) => {
                Self::new("The provider does not accept this key. Check it in Settings.")
            }
            400 if says(&["api key not valid", "api_key_invalid", "incorrect api key"]) => {
                Self::new("The provider does not accept this key. Check it in Settings.")
            }
            402 => Self::new(
                "There is no credit left at the provider. Add some there, then try again.",
            ),
            400 | 403 | 429 if says(&quota) => Self::new(
                "There is no credit left at the provider. Add some there, then try again.",
            ),
            400 | 404 | 422 if says(&["tool", "function call"]) => Self::new(
                "This model cannot use tools, and the assistant needs them. Choose another one in \
                 Settings.",
            ),
            404 => Self::new(
                "The provider does not have this model, or your key cannot use it. Choose another \
                 one in Settings.",
            ),
            400 | 413
                if says(&[
                    "too long",
                    "context length",
                    "context_length",
                    "too large",
                    "maximum context",
                ]) =>
            {
                Self::new("This conversation is too long for the model. Start a new one.")
            }
            408 | 409 | 429 | 500..=599 => {
                Self::broken("The provider is busy or has a problem. Wait a moment and try again.")
            }
            _ => {
                let message = Redactor::default().text(message.trim());
                let message = shorten(message.trim_end_matches('.'), 300);
                Self::new(if message.is_empty() {
                    format!("The provider answered with an error ({status}).")
                } else {
                    format!("The provider answered: {message}.")
                })
            }
        }
    }
}

impl From<reqwest::Error> for Failure {
    fn from(err: reqwest::Error) -> Self {
        Self::broken(if err.is_connect() {
            "The provider cannot be reached. Check the connection of this server."
        } else if err.is_timeout() {
            "The provider took too long to answer."
        } else {
            "The connection to the provider was lost."
        })
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self::Invalid(failure.message)
    }
}

pub fn find(id: &str) -> Result<&'static Provider> {
    PROVIDERS
        .iter()
        .find(|provider| provider.id == id)
        .ok_or_else(|| Error::Invalid("Plainship does not know this provider.".into()))
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("plainship/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(SILENCE)
        // The key must not follow a redirect to somewhere else.
        .redirect(Policy::none())
        .build()
        .map_err(|err| Error::Internal(err.to_string()))
}

impl Connection {
    pub fn provider(&self) -> Result<&'static Provider> {
        find(&self.provider)
    }

    /// Checks what the person typed.
    pub fn validate(&mut self) -> Result<()> {
        let provider = self.provider()?;
        let invalid = |message: &str| Err(Error::Invalid(message.into()));
        self.address = match (&self.address, provider.base.is_empty()) {
            (Some(address), true) => {
                let address = address.trim().trim_end_matches('/').to_owned();
                let url = Url::parse(&address).ok();
                let Some(url) = url.filter(|url| url.query().is_none() && url.fragment().is_none())
                else {
                    return invalid(
                        "That is not an address. It looks like https://models.example.com/v1.",
                    );
                };
                if !address::is_private(&url) {
                    return invalid(
                        "The address must start with https://, or be in the local network.",
                    );
                }
                if !url.username().is_empty() || url.password().is_some() {
                    return invalid("Put the key in its own field, and not in the address.");
                }
                Some(address)
            }
            (None, true) => return invalid("Type the address of the server."),
            (_, false) => None,
        };
        self.key = self
            .key
            .take()
            .map(|key| key.trim().to_owned())
            .filter(|key| !key.is_empty());
        match &self.key {
            Some(key) if key.len() > 1000 || !key.bytes().all(|byte| byte.is_ascii_graphic()) => {
                return invalid("That is not a key. Copy it again from the provider.");
            }
            None if !provider.base.is_empty() => return invalid("Type the key."),
            _ => {}
        }
        if self.model.len() > 200 {
            return invalid("The name of the model is too long.");
        }
        let amounts = [self.limit].into_iter().chain(
            self.price
                .map(|price| [price.input, price.output].map(Some))
                .into_iter()
                .flatten(),
        );
        for amount in amounts.flatten() {
            if !(0.0..=100_000.0).contains(&amount) {
                return invalid("That is not an amount in dollars.");
            }
        }
        Ok(())
    }

    /// Whether the saved key belongs to the same place, so that it is never
    /// sent to another one.
    pub fn same_place(&self, other: &Self) -> bool {
        self.provider == other.provider && self.address == other.address
    }

    pub fn price(&self) -> Option<Price> {
        prices::price(&self.provider, &self.model).or(self.price)
    }

    /// Whether its thinking still means something in a later answer. The others
    /// tie it to the exact words before it, which get shorter then.
    pub fn keeps_thinking(&self) -> bool {
        self.provider()
            .is_ok_and(|provider| provider.protocol == Protocol::Chat)
    }

    fn url(&self, path: &str) -> Result<String> {
        let base = self.address.as_deref().unwrap_or(self.provider()?.base);
        Ok(format!("{base}{path}"))
    }

    fn sign(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        let anthropic = self.provider()?.protocol == Protocol::Anthropic;
        let request = if anthropic {
            request.header("anthropic-version", "2026-10-21")
        } else {
            request
        };
        Ok(match &self.key {
            Some(key) if anthropic => request.header("x-api-key", key),
            Some(key) => request.bearer_auth(key),
            None => request,
        })
    }

    pub async fn models(&self, http: &Client) -> Result<Vec<Model>> {
        let path = match self.provider.as_str() {
            "anthropic" => "/models?limit=1000",
            "openrouter" => "/models?supported_parameters=tools",
            _ => "/models",
        };
        let request = self.sign(http.get(self.url(path)?))?;
        let answer = async {
            let response = check(request.send().await?).await?;
            let mut body = Vec::new();
            let mut chunks = response.bytes_stream();
            while let Some(chunk) = chunks.next().await {
                body.extend_from_slice(&chunk?);
                if body.len() > MAX_LIST {
                    return Err(Failure::new("The list of models is too long."));
                }
            }
            serde_json::from_slice::<Value>(&body)
                .map_err(|_| Failure::new("The provider sent a list that cannot be read."))
        };
        let answer = timeout(Duration::from_secs(30), answer)
            .await
            .map_err(|_| Error::Invalid("The provider took too long to answer.".into()))??;
        let mut models = list(&self.provider, &answer);
        if models.is_empty() {
            return Err(Error::Invalid(
                "The provider has no models that this key can use.".into(),
            ));
        }
        models.sort_by_key(|model| !model.suggested);
        Ok(models)
    }

    /// Asks the model, and gives its words to `say` as they come. `spent` gets
    /// what was used so far, also when it fails or nobody waits anymore.
    pub async fn ask(
        &self,
        http: &Client,
        mut prompt: Prompt<'_>,
        spent: &mut Usage,
        mut say: impl FnMut(&str),
    ) -> Result<Reply, Failure> {
        let internal = |err: Error| Failure::new(err.to_string());
        let provider = self.provider().map_err(internal)?;
        prompt.ask_usage = provider.ask_usage;
        prompt.limit = !provider.base.is_empty();
        let path = match provider.protocol {
            Protocol::Anthropic => "/messages",
            Protocol::Responses => "/responses",
            Protocol::Chat => "/chat/completions",
        };
        let url = self.url(path).map_err(internal)?;
        let body = prompt.body(provider.protocol);
        let mut attempt = 1;
        loop {
            let request = self.sign(http.post(&url).json(&body)).map_err(internal)?;
            let mut spoke = false;
            let answer = read(request, provider.protocol, spent, |words| {
                spoke = true;
                say(words);
            });
            match answer.await {
                // What was already shown cannot be said again in other words.
                Err(failure) if failure.again && !spoke && attempt < TRIES => {
                    let wait = Duration::from_secs(1 << attempt);
                    let wait = failure.after.unwrap_or(wait);
                    if wait > LONGEST_WAIT {
                        return Err(failure);
                    }
                    sleep(wait).await;
                    attempt += 1;
                }
                answer => return answer,
            }
        }
    }
}

async fn read(
    request: RequestBuilder,
    protocol: Protocol,
    spent: &mut Usage,
    mut say: impl FnMut(&str),
) -> Result<Reply, Failure> {
    let response = check(request.send().await?).await?;
    let mut chunks = response.bytes_stream();
    let mut events = Events::default();
    let mut reader = Reader::new(protocol);
    while let Some(chunk) = chunks.next().await {
        for data in events.push(&chunk?)? {
            let words = reader.event(&data)?;
            *spent = reader.usage();
            if !words.is_empty() {
                say(&words);
            }
        }
    }
    for data in events.end()? {
        let words = reader.event(&data)?;
        if !words.is_empty() {
            say(&words);
        }
    }
    *spent = reader.usage();
    reader.finish()
}

async fn check(response: Response) -> Result<Response, Failure> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status.is_redirection() {
        return Err(Failure::new(
            "The address leads to another one. Type the final address in Settings.",
        ));
    }
    let header = |name: &str| {
        let value = response.headers().get(name)?;
        value.to_str().ok().map(str::to_owned)
    };
    let after = header("retry-after")
        .and_then(|seconds| seconds.parse().ok())
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok());
    let refuses = header("x-should-retry").is_some_and(|value| value == "false");
    let error = read_error(response).await;
    let code = format!(
        "{} {} {}",
        error["type"].as_str().unwrap_or_default(),
        error["code"].as_str().unwrap_or_default(),
        error["details"]["error_code"].as_str().unwrap_or_default(),
    );
    let mut failure = Failure::explain(status.as_u16(), &code, &message_in(&error));
    failure.after = after;
    failure.again &= !refuses && status != StatusCode::CONFLICT;
    Err(failure)
}

/// The part that says what happened. Each provider puts it somewhere else.
async fn read_error(response: Response) -> Value {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(Ok(chunk)) = chunks.next().await {
        body.extend_from_slice(&chunk);
        if body.len() > 64 * 1024 {
            break;
        }
    }
    let Ok(mut answer) = serde_json::from_slice::<Value>(&body) else {
        return Value::Null;
    };
    if answer.is_array() {
        answer = answer[0].take();
    }
    match &answer["error"] {
        Value::Null => answer,
        Value::String(message) => serde_json::json!({ "message": message, "code": answer["code"] }),
        error => error.clone(),
    }
}

fn message_in(error: &Value) -> String {
    ["message", "detail"]
        .iter()
        .find_map(|name| match &error[name] {
            Value::Null => None,
            Value::String(message) => Some(message.clone()),
            other => Some(other.to_string()),
        })
        .unwrap_or_default()
}

/// Providers list models for images, voices and more next to the ones that
/// write.
fn writes(id: &str) -> bool {
    const OTHERS: [&str; 22] = [
        "embed",
        "tts",
        "image",
        "whisper",
        "dall-e",
        "moderation",
        "realtime",
        "audio",
        "transcribe",
        "video",
        "veo",
        "imagen",
        "live",
        "voice",
        "ocr",
        "guard",
        "sora",
        "babbage",
        "davinci",
        "aqa",
        "segment",
        "sam-",
    ];
    let id = id.to_lowercase();
    !OTHERS.iter().any(|other| id.contains(other))
}

fn list(provider: &str, answer: &Value) -> Vec<Model> {
    let models = answer["data"].as_array().into_iter().flatten();
    models
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let id = id.strip_prefix("models/").unwrap_or(id);
            if !writes(id) || id.len() > 200 {
                return None;
            }
            let name = ["display_name", "name"]
                .iter()
                .find_map(|name| model[name].as_str())
                .unwrap_or(id);
            Some(Model {
                id: id.to_owned(),
                name: name.to_owned(),
                price: prices::price(provider, id).or_else(|| listed_price(&model["pricing"])),
                suggested: prices::is_suggested(provider, id),
            })
        })
        .collect()
}

/// OpenRouter lists dollars for one token, as text. A negative one means that
/// it depends.
fn listed_price(pricing: &Value) -> Option<Price> {
    let price = |name: &str| {
        let price: f64 = pricing[name].as_str()?.parse().ok()?;
        (price >= 0.0).then_some(price * 1_000_000.0)
    };
    let input = price("prompt")?;
    Some(Price {
        input,
        cached: price("input_cache_read").unwrap_or(input),
        output: price("completion")?,
    })
}

#[cfg(test)]
pub mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, extract::State, http::HeaderMap, routing::post};
    use serde_json::json;

    use super::*;
    use crate::assistant::wire::{End, Message};

    pub fn connection(provider: &str, address: Option<String>) -> Connection {
        Connection {
            provider: provider.into(),
            address,
            key: Some("test-key".into()),
            model: "m".into(),
            limit: None,
            price: None,
        }
    }

    type Seen = Arc<Mutex<(Vec<(u16, String)>, Vec<HeaderMap>)>>;

    /// Answers each request with the next of `answers`.
    async fn fake(answers: &[(u16, &str)]) -> (String, Seen) {
        let answers = answers
            .iter()
            .map(|(status, body)| (*status, (*body).to_owned()));
        let seen: Seen = Arc::new(Mutex::new((answers.collect(), Vec::new())));
        let answer = |State(seen): State<Seen>, headers: HeaderMap| async move {
            let mut seen = seen.lock().unwrap();
            seen.1.push(headers);
            let (status, body) = seen.0.remove(0);
            let status = StatusCode::from_u16(status).unwrap();
            (status, [("retry-after", "0")], body)
        };
        let router = Router::new()
            .route("/chat/completions", post(answer))
            .route("/messages", post(answer))
            .route("/responses", post(answer))
            .with_state(seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(axum::serve(listener, router).into_future());
        (address, seen)
    }

    async fn ask(connection: &Connection) -> (String, Usage, Result<Reply, Failure>) {
        let messages = [Message::User("hi".into())];
        let prompt = Prompt {
            model: "m",
            system: "s",
            messages: &messages,
            tools: &[],
            ask_usage: false,
            limit: false,
        };
        let (mut words, mut spent) = (String::new(), Usage::default());
        let http = client().unwrap();
        let reply = connection
            .ask(&http, prompt, &mut spent, |more| words += more)
            .await;
        (words, spent, reply)
    }

    #[tokio::test]
    async fn each_protocol_streams_an_answer() {
        for (provider, header, stream) in [
            (
                "anthropic",
                ("x-api-key", "test-key"),
                "event: content_block_start\n\
                 data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
                 data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n\
                 data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
            ),
            (
                "openai",
                ("authorization", "Bearer test-key"),
                "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hello\"}\n\n\
                 data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"output_tokens\":3}}}\n\n",
            ),
            (
                "other",
                ("authorization", "Bearer test-key"),
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"},\"finish_reason\":\"stop\"}]}\n\n\
                 data: {\"choices\":[],\"usage\":{\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
            ),
        ] {
            // The first answer says to wait, and the second one works.
            let (address, seen) = fake(&[(529, "{}"), (200, stream)]).await;
            let (words, spent, reply) = ask(&connection(provider, Some(address))).await;
            assert_eq!(words, "Hello", "{provider}");
            assert_eq!(spent.output, 3, "{provider}");
            assert_eq!(reply.unwrap().end, End::Done);
            let headers = &seen.lock().unwrap().1;
            assert_eq!(headers.len(), 2);
            assert_eq!(headers[1][header.0], header.1);
        }
    }

    #[tokio::test]
    async fn failures_say_what_to_do() {
        let half = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n";
        for (status, body, expected, requests) in [
            (
                401,
                r#"{"error":{"message":"Incorrect API key provided: test-key"}}"#,
                "key",
                1,
            ),
            (
                429,
                r#"{"error":{"message":"You exceeded your quota","code":"insufficient_quota"}}"#,
                "credit",
                1,
            ),
            (402, "", "credit", 1),
            (
                404,
                r#"{"error":{"message":"No endpoints found that support tool use"}}"#,
                "tools",
                1,
            ),
            (
                404,
                r#"{"error":{"message":"model not found"}}"#,
                "model",
                1,
            ),
            (
                400,
                r#"[{"error":{"message":"API key not valid"}}]"#,
                "key",
                1,
            ),
            (503, "<html>", "busy", 3),
            (302, "", "address", 1),
            (200, half, "middle", 1),
            (
                200,
                "data: {\"error\":{\"code\":402,\"message\":\"x\"}}\n\n",
                "credit",
                1,
            ),
        ] {
            let (address, seen) = fake(&[(status, body); 3]).await;
            let (_, _, reply) = ask(&connection("other", Some(address))).await;
            let message = reply.unwrap_err().message;
            assert!(message.contains(expected), "{status} {body}: {message}");
            assert!(!message.contains("test-key"), "{message}");
            assert_eq!(seen.lock().unwrap().1.len(), requests, "{status} {body}");
        }
    }

    #[test]
    fn models_come_with_their_price() {
        let models = list(
            "openrouter",
            &json!({ "data": [
                { "id": "anthropic/claude-opus-5.6", "name": "Claude Opus 5.6",
                  "pricing": { "prompt": "0.000004", "completion": "0.00002" } },
                { "id": "openrouter/auto", "pricing": { "prompt": "-1", "completion": "-1" } },
                { "id": "x/text-embedding" },
            ] }),
        );
        assert_eq!(models.len(), 2);
        assert!(models[0].suggested);
        assert!((models[0].price.unwrap().output - 20.0).abs() < 1e-9);
        assert_eq!(
            (models[1].name.as_str(), models[1].price),
            ("openrouter/auto", None)
        );
        let models = list(
            "gemini",
            &json!({ "data": [{ "id": "models/gemini-helium" }] }),
        );
        assert_eq!(models[0].id, "gemini-helium");
    }

    #[test]
    fn addresses_and_keys_are_checked() {
        for (address, valid) in [
            (Some("https://models.example.com/v1/"), true),
            (Some("http://192.168.1.5:11434/v1"), true),
            (Some("http://models.example.com/v1"), false),
            (Some("https://me:pass@example.com"), false),
            (Some("models"), false),
            (None, false),
        ] {
            let mut connection = connection("other", address.map(str::to_owned));
            assert_eq!(connection.validate().is_ok(), valid, "{address:?}");
        }
        // An address must not take the key of a known provider somewhere else.
        let mut known = connection("openai", Some("https://evil.example.com".into()));
        known.validate().unwrap();
        assert_eq!(known.address, None);
        known.key = Some("two words".into());
        assert!(known.validate().is_err());
        known.key = None;
        assert!(known.validate().is_err());
    }
}
