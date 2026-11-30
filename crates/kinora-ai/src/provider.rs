//! The providers the user can choose from, their wire format, endpoints and default models.

/// Request / streaming format spoken by a provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Anthropic Messages API (`POST /v1/messages`, SSE `content_block_delta`).
    Anthropic,
    /// OpenAI Chat Completions (`POST /chat/completions`, SSE `choices[].delta.content`, `[DONE]`).
    OpenAiChat,
    /// Google Gemini (`POST /models/{m}:streamGenerateContent?alt=sse`).
    Gemini,
    /// Ollama (`POST /api/chat`, newline-delimited JSON).
    Ollama,
    /// A signed-in command-line tool (Claude Code, Codex CLI, Gemini CLI), see [`crate::cli`].
    Cli,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Provider {
    Anthropic,
    OpenAi,
    Gemini,
    OpenRouter,
    Groq,
    Mistral,
    DeepSeek,
    Xai,
    Ollama,
    Custom,
    /// Claude Code with the user's Claude Pro / Max subscription (`claude`).
    ClaudeCode,
    /// Codex CLI with the user's ChatGPT subscription (`codex`).
    Codex,
    /// Gemini CLI with the user's Google account (`gemini`).
    GeminiCli,
}

impl Provider {
    /// Every provider, in the order of the settings choice (`ai.provider` is an index here).
    pub const ALL: [Provider; 13] = [
        Provider::Anthropic,
        Provider::OpenAi,
        Provider::Gemini,
        Provider::OpenRouter,
        Provider::Groq,
        Provider::Mistral,
        Provider::DeepSeek,
        Provider::Xai,
        Provider::Ollama,
        Provider::Custom,
        Provider::ClaudeCode,
        Provider::Codex,
        Provider::GeminiCli,
    ];

    pub fn index(self) -> usize {
        Provider::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    pub fn from_index(i: i32) -> Provider {
        Provider::ALL.get(i.max(0) as usize).copied().unwrap_or(Provider::Anthropic)
    }

    /// Stable id (settings keys, credential target).
    pub fn id(self) -> &'static str {
        match self {
            Provider::Anthropic => "anthropic",
            Provider::OpenAi => "openai",
            Provider::Gemini => "gemini",
            Provider::OpenRouter => "openrouter",
            Provider::Groq => "groq",
            Provider::Mistral => "mistral",
            Provider::DeepSeek => "deepseek",
            Provider::Xai => "xai",
            Provider::Ollama => "ollama",
            Provider::Custom => "custom",
            Provider::ClaudeCode => "claude-code",
            Provider::Codex => "codex",
            Provider::GeminiCli => "gemini-cli",
        }
    }

    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.iter().copied().find(|p| p.id() == id)
    }

    /// English display name (translated by the caller where it is not a brand).
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic (Claude)",
            Provider::OpenAi => "OpenAI",
            Provider::Gemini => "Google Gemini",
            Provider::OpenRouter => "OpenRouter",
            Provider::Groq => "Groq",
            Provider::Mistral => "Mistral",
            Provider::DeepSeek => "DeepSeek",
            Provider::Xai => "xAI (Grok)",
            Provider::Ollama => "Ollama (local)",
            Provider::Custom => "Custom (OpenAI-compatible)",
            Provider::ClaudeCode => "Claude Code (Claude Pro/Max subscription)",
            Provider::Codex => "Codex CLI (ChatGPT subscription)",
            Provider::GeminiCli => "Gemini CLI (Google account)",
        }
    }

    pub fn format(self) -> Format {
        match self {
            Provider::Anthropic => Format::Anthropic,
            Provider::Gemini => Format::Gemini,
            Provider::Ollama => Format::Ollama,
            Provider::ClaudeCode | Provider::Codex | Provider::GeminiCli => Format::Cli,
            _ => Format::OpenAiChat,
        }
    }

    /// Default API base URL (no trailing slash). Custom has none.
    pub fn default_base(self) -> &'static str {
        match self {
            Provider::Anthropic => "https://api.anthropic.com/v1",
            Provider::OpenAi => "https://api.openai.com/v1",
            Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta",
            Provider::OpenRouter => "https://openrouter.ai/api/v1",
            Provider::Groq => "https://api.groq.com/openai/v1",
            Provider::Mistral => "https://api.mistral.ai/v1",
            Provider::DeepSeek => "https://api.deepseek.com/v1",
            Provider::Xai => "https://api.x.ai/v1",
            Provider::Ollama => "http://localhost:11434",
            Provider::Custom | Provider::ClaudeCode | Provider::Codex | Provider::GeminiCli => "",
        }
    }

    /// A signed-in command-line tool instead of an API (no key, no URL).
    pub fn is_cli(self) -> bool {
        self.format() == Format::Cli
    }

    /// The base URL can be edited (local / self-hosted servers).
    pub fn custom_base(self) -> bool {
        matches!(self, Provider::Ollama | Provider::Custom)
    }

    /// An API key is required (Ollama never needs one; a custom server may not; the CLIs use
    /// their own sign-in).
    pub fn needs_key(self) -> bool {
        !matches!(self, Provider::Ollama | Provider::Custom) && !self.is_cli()
    }

    /// Accepts a key at all (shows the key box).
    pub fn takes_key(self) -> bool {
        self != Provider::Ollama && !self.is_cli()
    }

    /// Suggested models (first = default). The user can type any model id.
    pub fn default_models(self) -> &'static [&'static str] {
        match self {
            Provider::Anthropic => &["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"],
            Provider::OpenAi => &["gpt-5-mini", "gpt-5", "gpt-4.1-mini"],
            Provider::Gemini => &["gemini-2.5-flash", "gemini-2.5-pro", "gemini-2.5-flash-lite"],
            Provider::OpenRouter => &["openrouter/auto", "google/gemini-2.5-flash", "openai/gpt-5-mini"],
            Provider::Groq => &["llama-3.3-70b-versatile", "llama-3.1-8b-instant", "openai/gpt-oss-120b"],
            Provider::Mistral => &["mistral-small-latest", "mistral-medium-latest", "mistral-large-latest"],
            Provider::DeepSeek => &["deepseek-chat", "deepseek-reasoner"],
            Provider::Xai => &["grok-4", "grok-3-mini"],
            Provider::Ollama => &["llama3.2", "qwen2.5", "gemma3"],
            Provider::Custom => &[],
            // "default" = the CLI's own choice (no --model)
            Provider::ClaudeCode => &["default", "sonnet", "haiku", "opus"],
            Provider::Codex => &["default", "gpt-5", "gpt-5-codex"],
            Provider::GeminiCli => &["default", "gemini-2.5-flash", "gemini-2.5-pro"],
        }
    }

    pub fn default_model(self) -> &'static str {
        self.default_models().first().copied().unwrap_or("")
    }

    /// Where to create a key.
    pub fn key_url(self) -> &'static str {
        match self {
            Provider::Anthropic => "https://console.anthropic.com/settings/keys",
            Provider::OpenAi => "https://platform.openai.com/api-keys",
            Provider::Gemini => "https://aistudio.google.com/apikey",
            Provider::OpenRouter => "https://openrouter.ai/keys",
            Provider::Groq => "https://console.groq.com/keys",
            Provider::Mistral => "https://console.mistral.ai/api-keys",
            Provider::DeepSeek => "https://platform.deepseek.com/api_keys",
            Provider::Xai => "https://console.x.ai",
            Provider::Ollama => "https://ollama.com/download",
            Provider::Custom => "",
            Provider::ClaudeCode => "https://docs.claude.com/en/docs/claude-code",
            Provider::Codex => "https://github.com/openai/codex",
            Provider::GeminiCli => "https://github.com/google-gemini/gemini-cli",
        }
    }

    /// Windows Credential Manager target of the key.
    pub fn cred_target(self) -> String {
        format!("Kinora/AI/{}", self.id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_formats() {
        for (i, p) in Provider::ALL.iter().enumerate() {
            assert_eq!(Provider::from_id(p.id()), Some(*p));
            assert_eq!(Provider::from_index(i as i32), *p);
            assert_eq!(p.index(), i);
            assert!(p.cred_target().starts_with("Kinora/AI/"));
            assert!(!p.default_base().ends_with('/'));
        }
        assert_eq!(Provider::Groq.format(), Format::OpenAiChat);
        assert_eq!(Provider::Ollama.format(), Format::Ollama);
        assert!(!Provider::Ollama.needs_key() && !Provider::Ollama.takes_key());
        assert_eq!(Provider::from_index(99), Provider::Anthropic);
        for p in [Provider::ClaudeCode, Provider::Codex, Provider::GeminiCli] {
            assert!(p.is_cli() && !p.needs_key() && !p.takes_key() && !p.custom_base(), "{p:?}");
            assert_eq!(p.default_model(), "default");
        }
        // New providers only append: saved `ai.provider` indexes keep their meaning.
        assert_eq!(Provider::from_index(9), Provider::Custom);
    }
}
