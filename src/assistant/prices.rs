//! What models cost, and which ones their makers suggest for work like this.
//! The only place to update when that changes.

use super::wire::Usage;

/// When the prices were read from the page of each provider. The interface
/// shows it next to the total.
pub const CHECKED: &str = "2026-12-24";

/// Dollars for a million tokens.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

/// Models that the documentation of their provider names for everyday work with
/// tools. Nobody here tested them, and the interface says so.
const SUGGESTED: &[(&str, &str)] = &[
    ("anthropic", "claude-opus-5-6"),
    ("anthropic", "claude-sonnet-5-6"),
    ("openai", "gpt-6.2-sol"),
    ("gemini", "gemini-helium"),
    ("xai", "grok-4.7"),
    ("groq", "openai/gpt-oss-120b"),
    ("openrouter", "anthropic/claude-opus-5.6"),
    ("openrouter", "anthropic/claude-sonnet-5.6"),
    ("meta", "muse-spark-1.3"),
    ("mistral", "mistral-medium-latest"),
    ("deepseek", "deepseek-v4-pro"),
];

/// Input, input read from a cache, and output. When the price depends on the
/// hour, it is the highest one.
const PRICES: &[(&str, &str, f64, f64, f64)] = &[
    ("anthropic", "claude-fable-5-2", 8.0, 0.2, 40.0),
    ("anthropic", "claude-fable-5-1", 10.0, 0.25, 50.0),
    ("anthropic", "claude-fable-5", 10.0, 1.0, 50.0),
    ("anthropic", "claude-opus-5-6", 4.0, 0.2, 20.0),
    ("anthropic", "claude-opus-5-5", 4.0, 0.2, 20.0),
    ("anthropic", "claude-opus-5", 5.0, 0.5, 25.0),
    ("anthropic", "claude-opus-4-8", 5.0, 0.5, 25.0),
    ("anthropic", "claude-opus-4-7", 5.0, 0.5, 25.0),
    ("anthropic", "claude-opus-4-6", 5.0, 0.5, 25.0),
    ("anthropic", "claude-opus-4-5", 5.0, 0.5, 25.0),
    ("anthropic", "claude-sonnet-5-6", 2.0, 0.1, 10.0),
    ("anthropic", "claude-sonnet-5-5", 2.0, 0.1, 10.0),
    ("anthropic", "claude-sonnet-5", 2.0, 0.2, 10.0),
    ("anthropic", "claude-sonnet-4-6", 3.0, 0.3, 15.0),
    ("anthropic", "claude-haiku-5-5", 0.1, 0.01, 0.5),
    ("anthropic", "claude-haiku-4-5", 1.0, 0.1, 5.0),
    ("openai", "gpt-6.3-astra", 8.0, 0.4, 40.0),
    ("openai", "gpt-6.2-astra", 8.0, 0.4, 40.0),
    ("openai", "gpt-6.2-sol", 2.0, 0.1, 10.0),
    ("openai", "gpt-6.1-sol", 2.0, 0.1, 10.0),
    ("openai", "gpt-6.1-terra", 1.0, 0.05, 5.0),
    ("openai", "gpt-6-astra", 10.0, 1.0, 50.0),
    ("openai", "gpt-6-sol", 2.0, 0.2, 10.0),
    ("openai", "gpt-6-luna", 0.1, 0.01, 0.5),
    ("openai", "gpt-5.6-sol", 5.0, 0.5, 30.0),
    ("openai", "gpt-5.6-terra", 2.0, 0.2, 12.0),
    ("openai", "gpt-5.6-luna", 0.2, 0.02, 1.2),
    ("openai", "gpt-5.5", 5.0, 0.5, 30.0),
    ("openai", "gpt-5.4", 2.5, 0.25, 15.0),
    ("openai", "gpt-5.4-mini", 0.75, 0.075, 4.5),
    ("openai", "gpt-5.4-nano", 0.2, 0.02, 1.25),
    ("gemini", "gemini-4-carbon", 4.0, 0.2, 20.0),
    ("gemini", "gemini-4-neon", 3.0, 0.15, 15.0),
    ("gemini", "gemini-4-hydrogen", 1.5, 0.075, 7.5),
    ("gemini", "gemini-helium", 1.5, 0.075, 7.5),
    ("gemini", "gemini-3.8-flash", 1.5, 0.15, 7.5),
    ("gemini", "gemini-3.6-flash", 1.5, 0.15, 7.5),
    ("gemini", "gemini-3.5-flash-lite", 0.3, 0.03, 2.5),
    ("gemini", "gemini-3.1-pro-preview", 2.0, 0.2, 12.0),
    ("gemini", "gemini-3.1-flash-lite", 0.25, 0.025, 1.5),
    ("xai", "grok-4.7", 2.0, 0.5, 6.0),
    ("xai", "grok-4.6", 2.0, 0.5, 6.0),
    ("xai", "grok-4.5", 2.0, 0.3, 6.0),
    ("xai", "grok-4.3", 1.25, 0.2, 2.5),
    ("groq", "openai/gpt-oss-120b", 0.33, 0.33, 0.71),
    ("groq", "openai/gpt-oss-20b", 0.17, 0.17, 0.36),
    ("groq", "qwen/qwen3.8-27b", 0.8, 0.8, 4.0),
    ("meta", "muse-wonder-1.0", 4.0, 0.2, 20.0),
    ("meta", "muse-spark-1.3", 1.25, 0.15, 4.25),
    ("meta", "muse-ember-1.1", 0.07, 0.002, 0.35),
    ("mistral", "mistral-medium-latest", 1.5, 0.15, 7.5),
    ("mistral", "mistral-medium-3-5", 1.5, 0.15, 7.5),
    ("deepseek", "deepseek-flash", 0.3, 0.006, 1.2),
    ("deepseek", "deepseek-v4-pro", 1.32, 0.044, 3.96),
];

pub fn is_suggested(provider: &str, model: &str) -> bool {
    SUGGESTED.contains(&(provider, model))
}

pub fn price(provider: &str, model: &str) -> Option<Price> {
    PRICES
        .iter()
        .find(|(of, name, ..)| *of == provider && (*name == model || dated(name, model)))
        .map(|&(.., input, cached, output)| Price {
            input,
            cached,
            output,
        })
}

/// Whether `model` is `name` with a date after it, like `-20251001`. Anything
/// else after a name is another model.
fn dated(name: &str, model: &str) -> bool {
    model
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|date| {
            date.len() >= 8 && date.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        })
}

impl Price {
    pub fn of(&self, usage: &Usage) -> f64 {
        // Writing to a cache costs a quarter more where it is not free.
        (usage.input as f64 * self.input
            + usage.cached as f64 * self.cached
            + usage.written as f64 * self.input * 1.25
            + usage.output as f64 * self.output)
            / 1_000_000.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_price_is_only_used_for_its_own_model() {
        assert_eq!(price("openai", "gpt-5.4").unwrap().input, 2.5);
        assert_eq!(price("openai", "gpt-5.4-2026-03-05").unwrap().input, 2.5);
        assert_eq!(price("openai", "gpt-5.4-mini").unwrap().input, 0.75);
        assert_eq!(price("openai", "gpt-5.4-pro"), None);
        assert_eq!(price("other", "gpt-5.4"), None);
        for (provider, model) in SUGGESTED {
            let listed = *provider == "openrouter" || price(provider, model).is_some();
            assert!(listed, "{model} has no price");
        }
    }

    #[test]
    fn each_kind_of_token_has_its_price() {
        let price = price("anthropic", "claude-opus-5-6").unwrap();
        let usage = Usage {
            input: 1_000_000,
            cached: 1_000_000,
            written: 1_000_000,
            output: 100_000,
            cost: None,
        };
        assert!((price.of(&usage) - (4.0 + 0.2 + 5.0 + 2.0)).abs() < 1e-9);
    }
}
