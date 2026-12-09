//! Provider metadata shared by settings, UI initialization and request routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Protocol {
    ChatCompletions,
    Gemini,
    Ollama,
    Responses,
}

/// How a provider encodes the thinking level for a model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Thinking {
    ReasoningEffort,
    /// Gemini `thinkingLevel`; the slice lists every level the model documents.
    GeminiLevel(&'static [&'static str]),
    /// Gemini 2.5 `thinkingBudget` range.
    GeminiBudget { max: i32, can_disable: bool },
    Ollama,
    Unsloth,
    Mimo,
    DeepSeek,
    OpenRouter,
}

/// Canonical levels ordered from least to most reasoning.
const THINKING_LEVELS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

// Gemini `thinkingLevel` ranges. Gemini 3.7/3.8 Flash and the Pro models reject
// MINIMAL, XHIGH only exists on some Gemini 4 models, so every family lists
// exactly what it documents.
const GEMINI_FLASH_LEVELS: &[&str] = &["minimal", "low", "medium", "high"];
const GEMINI_PRO_LEVELS: &[&str] = &["low", "high"];
const GEMINI_LOW_TO_HIGH: &[&str] = &["low", "medium", "high"];
const GEMINI_4_LEVELS: &[&str] = &["low", "medium", "high", "xhigh"];
/// Gemma 4 through the Gemini API: MINIMAL disables reasoning, HIGH is the other tier.
const GEMMA_LEVELS: &[&str] = &["minimal", "high"];

// Gemini 2.5 thinking budgets.
const GEMINI_25_FLASH_MAX_BUDGET: i32 = 24576;
const GEMINI_25_PRO_MAX_BUDGET: i32 = 32768;

// Cerebras `reasoning_effort` ranges.
const CEREBRAS_GPT_OSS_LEVELS: &[&str] = &["low", "medium", "high"];
const CEREBRAS_GEMMA_LEVELS: &[&str] = &["none", "low", "medium", "high"];

/// Picks the closest level the model accepts. Documented levels are never changed;
/// only unsupported requests move, and ties go to the higher level so quality is
/// not silently reduced.
pub(crate) fn nearest_level(
    supported: &'static [&'static str],
    level: &str,
) -> Option<&'static str> {
    let target = THINKING_LEVELS.iter().position(|item| *item == level)?;
    let mut closest = None;
    for candidate in supported.iter().copied() {
        let Some(index) = THINKING_LEVELS.iter().position(|item| *item == candidate) else {
            continue;
        };
        let distance = index.abs_diff(target);
        if closest.map_or(true, |(best, _)| distance <= best) {
            closest = Some((distance, candidate));
        }
    }
    closest.map(|(_, candidate)| candidate)
}

pub(crate) struct ModelOverride {
    pub(crate) model: &'static str,
    pub(crate) prefix: bool,
    pub(crate) protocol: Protocol,
    pub(crate) thinking: Thinking,
}

pub(crate) struct Provider {
    pub(crate) name: &'static str,
    pub(crate) model_key: &'static str,
    pub(crate) endpoint: &'static str,
    pub(crate) models: &'static [&'static str],
    pub(crate) protocol: Protocol,
    pub(crate) thinking: Thinking,
    pub(crate) overrides: &'static [ModelOverride],
    pub(crate) key_target: Option<&'static str>,
    pub(crate) key_file: Option<&'static str>,
    pub(crate) key_env: Option<&'static str>,
    pub(crate) default_key: &'static str,
    pub(crate) auto_sync: bool,
    pub(crate) session_header: bool,
}

pub(crate) const PROVIDER_LMSTUDIO: &str = "LMStudio";

// Order is also the order in the provider dropdown. The first model is the default.
pub(crate) static PROVIDERS: &[Provider] = &[
    Provider {
        name: PROVIDER_LMSTUDIO,
        model_key: "lm_model",
        endpoint: "http://localhost:1234/v1",
        models: &[
            "unsloth/gemma-4-26b-a4b-it",
            "qwen/qwen3.5-9b",
            "translate-gemma-12b-it",
            "gemma-4-e4b-it",
            "gemma-4-31b-it",
            "qwen3.5-4b",
        ],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::ReasoningEffort,
        overrides: &[],
        key_target: None,
        key_file: None,
        key_env: None,
        default_key: "lm-studio",
        auto_sync: true,
        session_header: false,
    },
    Provider {
        name: "Google Gemini",
        model_key: "gemini_model",
        endpoint: "https://generativelanguage.googleapis.com",
        models: &[
            "gemini-flash-lite-latest",
            "gemini-flash-latest",
            "gemini-pro-latest",
            "gemma-4-26b-a4b-it",
            "gemma-4-31b-it",
        ],
        protocol: Protocol::Gemini,
        // Fallback for unrecognized models: only the levels that every current
        // Gemini 3/4 model accepts. Known families and aliases override this below.
        thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
        overrides: &[
            ModelOverride {
                model: "gemma-4",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMMA_LEVELS),
            },
            // The Developer API redirects these 2.5 models to Gemini 3 models, which
            // reject thinkingBudget; follow the redirect target's levels instead.
            ModelOverride {
                model: "gemini-2.5-pro",
                prefix: false,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-2.5-flash",
                prefix: false,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_FLASH_LEVELS),
            },
            // Pinned 2.5 versions are not redirected and keep their thinking budgets.
            ModelOverride {
                model: "gemini-2.5-pro",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiBudget {
                    max: GEMINI_25_PRO_MAX_BUDGET,
                    can_disable: false,
                },
            },
            ModelOverride {
                model: "gemini-2.5",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiBudget {
                    max: GEMINI_25_FLASH_MAX_BUDGET,
                    can_disable: true,
                },
            },
            ModelOverride {
                model: "gemini-3-pro",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_PRO_LEVELS),
            },
            ModelOverride {
                model: "gemini-3.1-pro",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            // MINIMAL is still accepted by these Flash families.
            ModelOverride {
                model: "gemini-3.5-flash-lite",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_FLASH_LEVELS),
            },
            ModelOverride {
                model: "gemini-3.6-flash",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_FLASH_LEVELS),
            },
            ModelOverride {
                model: "gemini-3-flash",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_FLASH_LEVELS),
            },
            // Gemini 3.7 and 3.8 Flash no longer accept MINIMAL.
            ModelOverride {
                model: "gemini-3.7-flash",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-3.8-flash",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-4-carbon",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-4-argon",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-4",
                prefix: true,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_4_LEVELS),
            },
            // `latest` aliases follow the model Google currently serves there; update
            // these rules if Google repoints an alias to a different family.
            ModelOverride {
                model: "gemini-flash-lite-latest",
                prefix: false,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_FLASH_LEVELS),
            },
            ModelOverride {
                model: "gemini-flash-latest",
                prefix: false,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
            ModelOverride {
                model: "gemini-pro-latest",
                prefix: false,
                protocol: Protocol::Gemini,
                thinking: Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH),
            },
        ],
        key_target: Some("ocr_trans/google-gemini-api-key"),
        key_file: Some("gemini.txt"),
        key_env: None,
        default_key: "",
        auto_sync: false,
        session_header: false,
    },
    Provider {
        name: "Cerebras",
        model_key: "cerebras_model",
        endpoint: "https://api.cerebras.ai/v1",
        models: &["gemma-4-31b", "gpt-oss-120b", "zai-glm-4.7"],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::ReasoningEffort,
        overrides: &[],
        key_target: Some("ocr_trans/cerebras-api-key"),
        key_file: Some("cerebras.txt"),
        key_env: None,
        default_key: "",
        auto_sync: false,
        session_header: false,
    },
    Provider {
        name: "Ollama",
        model_key: "ollama_model",
        endpoint: "http://localhost:11434/api",
        models: &[
            "gemma4",
            "llava",
            "moondream",
            "qwen2.5vl:7b",
            "gpt-oss:120b-cloud",
        ],
        protocol: Protocol::Ollama,
        thinking: Thinking::Ollama,
        overrides: &[],
        key_target: None,
        key_file: None,
        key_env: None,
        default_key: "",
        auto_sync: true,
        session_header: false,
    },
    Provider {
        name: "Ollama Cloud",
        model_key: "ollama_cloud_model",
        endpoint: "https://ollama.com/api",
        models: &["gemma4:31b", "gpt-oss:120b", "gpt-oss:20b"],
        protocol: Protocol::Ollama,
        thinking: Thinking::Ollama,
        overrides: &[],
        key_target: Some("ocr_trans/ollama-cloud-api-key"),
        key_file: Some("ollama_cloud.txt"),
        key_env: Some("OLLAMA_API_KEY"),
        default_key: "",
        auto_sync: true,
        session_header: false,
    },
    Provider {
        name: "Unsloth Desktop",
        model_key: "unsloth_model",
        endpoint: "http://localhost:8888/v1",
        models: &["default"],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::Unsloth,
        overrides: &[],
        key_target: Some("ocr_trans/unsloth-api-key"),
        key_file: None,
        key_env: Some("UNSLOTH_STUDIO_AUTH_TOKEN"),
        default_key: "",
        auto_sync: true,
        session_header: false,
    },
    Provider {
        name: "OpenCode Go",
        model_key: "opencode_go_model",
        endpoint: "https://opencode.ai/zen/go/v1",
        models: &[
            "kimi-k3",
            "glm-5.3",
            "deepseek-v4-flash",
            "mimo-v2.5",
            "gpt-5.6-luna",
        ],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::ReasoningEffort,
        overrides: &[
            ModelOverride {
                model: "gpt-5.6-luna",
                prefix: false,
                protocol: Protocol::Responses,
                thinking: Thinking::ReasoningEffort,
            },
            ModelOverride {
                model: "deepseek",
                prefix: true,
                protocol: Protocol::ChatCompletions,
                thinking: Thinking::DeepSeek,
            },
            ModelOverride {
                model: "mimo-v2.5",
                prefix: true,
                protocol: Protocol::ChatCompletions,
                thinking: Thinking::Mimo,
            },
        ],
        key_target: Some("ocr_trans/opencode-go-api-key"),
        key_file: None,
        key_env: Some("OPENCODE_GO_API_KEY"),
        default_key: "",
        auto_sync: true,
        session_header: true,
    },
    Provider {
        name: "OpenCode Zen",
        model_key: "opencode_zen_model",
        endpoint: "https://opencode.ai/zen/v1",
        models: &[
            "gpt-5.5",
            "claude-sonnet-4-6",
            "deepseek-v4-flash",
            "kimi-k3",
        ],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::ReasoningEffort,
        overrides: &[ModelOverride {
            model: "deepseek",
            prefix: true,
            protocol: Protocol::ChatCompletions,
            thinking: Thinking::DeepSeek,
        }],
        key_target: Some("ocr_trans/opencode-zen-api-key"),
        key_file: None,
        key_env: Some("OPENCODE_ZEN_API_KEY"),
        default_key: "",
        auto_sync: true,
        session_header: true,
    },
    Provider {
        name: "OpenRouter",
        model_key: "openrouter_model",
        endpoint: "https://openrouter.ai/api/v1",
        models: &[
            "google/gemini-2.5-flash",
            "openai/gpt-4.1-mini",
            "anthropic/claude-sonnet-4.6",
        ],
        protocol: Protocol::ChatCompletions,
        thinking: Thinking::OpenRouter,
        overrides: &[],
        key_target: Some("ocr_trans/openrouter-api-key"),
        key_file: None,
        key_env: Some("OPENROUTER_API_KEY"),
        default_key: "",
        auto_sync: true,
        session_header: false,
    },
];

pub(crate) fn provider(name: &str) -> &'static Provider {
    PROVIDERS
        .iter()
        .find(|item| item.name == name)
        .unwrap_or(&PROVIDERS[0])
}

impl Provider {
    fn model_override(&self, model: &str) -> Option<&ModelOverride> {
        self.overrides.iter().find(|rule| {
            if rule.prefix {
                model.starts_with(rule.model)
            } else {
                model == rule.model
            }
        })
    }

    pub(crate) fn protocol(&self, model: &str) -> Protocol {
        self.model_override(model)
            .map_or(self.protocol, |rule| rule.protocol)
    }

    pub(crate) fn thinking(&self, model: &str) -> Thinking {
        self.model_override(model)
            .map_or(self.thinking, |rule| rule.thinking)
    }

    /// Effort values the model documents for an OpenAI-style `reasoning_effort`.
    /// `None` means the range is unknown, so the requested level is forwarded as-is.
    pub(crate) fn reasoning_efforts(&self, model: &str) -> Option<&'static [&'static str]> {
        let model = model.trim().to_lowercase();
        if self.name == "Cerebras" {
            if model.contains("gpt-oss") {
                return Some(CEREBRAS_GPT_OSS_LEVELS);
            }
            if model.contains("gemma") {
                return Some(CEREBRAS_GEMMA_LEVELS);
            }
        }
        None
    }

    pub(crate) fn model_options(&self, saved: &str, legacy_model: &str) -> (Vec<String>, usize) {
        let mut models: Vec<String> = self.models.iter().map(|model| (*model).into()).collect();
        if self.name == PROVIDER_LMSTUDIO
            && !legacy_model.is_empty()
            && !models.iter().any(|m| m == legacy_model)
        {
            models.insert(0, legacy_model.into());
        }
        if !saved.is_empty() && !models.iter().any(|model| model == saved) {
            models.push(saved.into());
        }
        let index = models.iter().position(|model| model == saved).unwrap_or(0);
        (models, index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_have_unique_names_keys_and_usable_defaults() {
        let mut names = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        let mut targets = std::collections::HashSet::new();
        for definition in PROVIDERS {
            assert!(names.insert(definition.name));
            assert!(keys.insert(definition.model_key));
            assert!(!definition.models.is_empty());
            assert!(reqwest::Url::parse(definition.endpoint).is_ok());
            if let Some(target) = definition.key_target {
                assert!(targets.insert(target));
            }
            let (models, index) =
                definition.model_options("saved-custom-model", "legacy-local-model");
            assert_eq!(models[index], "saved-custom-model");
            let (models, index) = definition.model_options("", "");
            assert_eq!(models[index], definition.models[0]);
        }
        assert_eq!(provider("unknown provider").name, PROVIDER_LMSTUDIO);
    }

    #[test]
    fn model_overrides_are_scoped_to_the_provider() {
        let go = provider("OpenCode Go");
        assert_eq!(go.protocol("gpt-5.6-luna"), Protocol::Responses);
        assert_eq!(go.protocol("gpt-5.6-luna-other"), Protocol::ChatCompletions);
        assert_eq!(go.thinking("mimo-v2.5-variant"), Thinking::Mimo);
        assert_eq!(
            provider(PROVIDER_LMSTUDIO).protocol("gpt-5.6-luna"),
            Protocol::ChatCompletions
        );
        assert_eq!(
            provider("OpenCode Zen").thinking("mimo-v2.5"),
            Thinking::ReasoningEffort
        );
        assert_eq!(
            provider("OpenCode Go").thinking("deepseek-v4-flash"),
            Thinking::DeepSeek
        );
        assert_eq!(
            provider("OpenCode Zen").thinking("deepseek-v4-flash"),
            Thinking::DeepSeek
        );
        assert_eq!(
            provider(PROVIDER_LMSTUDIO).thinking("deepseek-v4-flash"),
            Thinking::ReasoningEffort
        );
        assert_eq!(
            provider("OpenRouter").thinking("deepseek-v4-flash"),
            Thinking::OpenRouter
        );
        let gemini = provider("Google Gemini");
        // Redirected 2.5 aliases use the redirect target's levels.
        assert_eq!(
            gemini.thinking("gemini-2.5-flash"),
            Thinking::GeminiLevel(GEMINI_FLASH_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-2.5-pro"),
            Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH)
        );
        // Pinned versions keep the documented budgets.
        assert_eq!(
            gemini.thinking("gemini-2.5-flash-001"),
            Thinking::GeminiBudget {
                max: GEMINI_25_FLASH_MAX_BUDGET,
                can_disable: true
            }
        );
        assert_eq!(
            gemini.thinking("gemini-2.5-pro-001"),
            Thinking::GeminiBudget {
                max: GEMINI_25_PRO_MAX_BUDGET,
                can_disable: false
            }
        );
        // 3.7/3.8 Flash dropped MINIMAL; 3.5 Lite and 3.6 Flash still accept it.
        assert_eq!(
            gemini.thinking("gemini-3.7-flash"),
            Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH)
        );
        assert_eq!(
            gemini.thinking("gemini-3.8-flash"),
            Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH)
        );
        assert_eq!(
            gemini.thinking("gemini-3.5-flash-lite"),
            Thinking::GeminiLevel(GEMINI_FLASH_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-flash-lite-latest"),
            Thinking::GeminiLevel(GEMINI_FLASH_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-flash-latest"),
            Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH)
        );
        assert_eq!(
            gemini.thinking("gemma-4-31b-it"),
            Thinking::GeminiLevel(GEMMA_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-3-pro-preview"),
            Thinking::GeminiLevel(GEMINI_PRO_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-4-hydrogen"),
            Thinking::GeminiLevel(GEMINI_4_LEVELS)
        );
        assert_eq!(
            gemini.thinking("gemini-4-carbon"),
            Thinking::GeminiLevel(GEMINI_LOW_TO_HIGH)
        );
        assert_eq!(
            provider("Cerebras").reasoning_efforts("gpt-oss-120b"),
            Some(CEREBRAS_GPT_OSS_LEVELS)
        );
        assert_eq!(
            provider("Cerebras").reasoning_efforts("gemma-4-31b"),
            Some(CEREBRAS_GEMMA_LEVELS)
        );
        assert_eq!(provider("Cerebras").reasoning_efforts("zai-glm-4.7"), None);
    }

    #[test]
    fn nearest_level_keeps_supported_values_and_moves_unsupported_ones() {
        for level in GEMMA_LEVELS {
            assert_eq!(nearest_level(GEMMA_LEVELS, level), Some(*level));
        }
        assert_eq!(nearest_level(GEMMA_LEVELS, "none"), Some("minimal"));
        assert_eq!(nearest_level(GEMMA_LEVELS, "low"), Some("minimal"));
        assert_eq!(nearest_level(GEMMA_LEVELS, "medium"), Some("high"));
        assert_eq!(nearest_level(GEMINI_4_LEVELS, "xhigh"), Some("xhigh"));
        assert_eq!(nearest_level(GEMINI_FLASH_LEVELS, "xhigh"), Some("high"));
        assert_eq!(nearest_level(GEMINI_FLASH_LEVELS, "max"), Some("high"));
        assert_eq!(nearest_level(GEMINI_PRO_LEVELS, "medium"), Some("high"));
        assert_eq!(nearest_level(GEMINI_FLASH_LEVELS, "default"), None);
    }
}
