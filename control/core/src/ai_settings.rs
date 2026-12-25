//! The AI page's model: which reviewed pair each task uses, the gateway's limits, and the list of
//! changes shown before anything is saved. The gateway checks the file again before it is
//! written (`mio-gateway kontrollera-konfiguration`); these checks only keep the form honest.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

pub const TASKS: [(&str, &str); 3] = [("ask", "Frågor"), ("everyday", "Vardag"), ("lesson", "Lektioner")];

/// The task whose pair is the gateway's default. It never reasons, so the default is valid for
/// every task that follows it.
pub const DEFAULT_TASK: &str = "ask";

/// Prices per million tokens, in dollars.
#[derive(Clone, Debug, PartialEq)]
pub struct Price {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub as_of: String,
}

/// Mistral's list prices, reviewed 2026-11-20, for a gateway that does not send `prices` with its
/// model list. Matched on the model family so that the exact model ID (chosen in the gateway's
/// reviewed profiles) is not repeated here.
const REVIEWED_PRICES: [(&str, &str, f64, f64); 2] = [("mistral", "mistral-small", 0.15, 0.60), ("mistral", "mistral-large", 0.70, 2.10)];
const REVIEWED_PRICES_AS_OF: &str = "2026-11-20";

/// What "Prova" sends: one short made-up call per task the pair may serve (`mio-gateway prova`
/// tries a pair that reasons on `lesson` alone). A rough upper bound in tokens per call for the
/// estimate shown next to the button; reasoning counts as output.
pub const TRIAL_INPUT_TOKENS_PER_CALL: u64 = 1_500;
pub const TRIAL_OUTPUT_TOKENS_PER_CALL: u64 = 500;
/// `max_tokens` for a lesson on a pair that reasons: the gateway's
/// `LESSON_REASONING_MAX_OUTPUT_TOKENS` (`server/src/config.rs`), so the estimate covers a full
/// answer with its thinking.
pub const TRIAL_REASONING_OUTPUT_TOKENS: u64 = 12_000;

/// `gateway.env`'s list of candidates approved after a passed trial, written only by the panel's
/// helper: `provider=model@fingerprint` entries separated by commas (`server/src/config.rs`).
pub const APPROVED_CANDIDATES_KEY: &str = "MIO_APPROVED_CANDIDATES";

/// The fingerprint an approval is bound to: the first 16 hex characters of the key's SHA-256,
/// the same value `server/src/model_profiles.rs` computes. The gateway accepts an approval only
/// when it matches the key in the file, so replacing a key takes its approvals with it (MIO-78).
///
/// Sixteen characters separate any two keys this gateway will see, and they cannot be turned
/// back into the key. The key itself is never written to a list, a log or the panel.
pub fn key_fingerprint(key: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(key.as_bytes()).iter().take(8).map(|byte| format!("{byte:02x}")).collect()
}

/// The lesson reasoning level in `gateway.env` (MIO-44).
pub const LESSON_REASONING_KEY: &str = "MIO_LESSON_REASONING";

/// The one task a model that always reasons may serve, as in the gateway.
pub const REASONING_TASK: &str = "lesson";

/// A reasoning level as the panel shows it.
pub fn reasoning_level_name(level: &str) -> &str {
    match level {
        "low" => "Låg",
        "medium" => "Medel",
        "high" => "Hög",
        other => other,
    }
}

/// One provider and model pair from `mio-gateway granskade-modeller`.
#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub provider: String,
    pub model: String,
    pub secret_variable: String,
    /// `"0"`, or `"provider-default"` when the provider refuses temperature.
    pub temperature: String,
    /// Why a candidate cannot be chosen; `None` for a reviewed or approved pair.
    pub blocked: Option<String>,
    /// A candidate listed in `MIO_APPROVED_CANDIDATES`: selectable like a reviewed pair.
    pub approved: bool,
    /// `"off"` or the reviewed reasoning level; `None` from a gateway that does not say.
    pub reasoning: Option<String>,
    /// The levels the user may choose for lessons (`reasoningLevels`); empty when reasoning is off.
    pub reasoning_levels: Vec<String>,
    /// The tasks the pair may be chosen for; `None` means all of them.
    pub tasks: Option<Vec<String>>,
    /// From the model list's `prices`, or the reviewed constant above.
    pub price: Option<Price>,
}

impl Pair {
    pub fn label(&self) -> String {
        format!("{} · {}", provider_name(&self.provider), self.model)
    }

    pub fn is(&self, provider: &str, model: &str) -> bool {
        self.provider == provider && self.model == model
    }

    pub fn allows(&self, task: &str) -> bool {
        self.tasks.as_ref().is_none_or(|tasks| tasks.iter().any(|allowed| allowed == task))
    }

    /// Whether the pair reasons at all (anything but `"off"`).
    pub fn reasons(&self) -> bool {
        self.reasoning.as_deref().is_some_and(|reasoning| reasoning != "off")
    }

    /// "Resonerar (hög) · bara Lektioner", or `None` for a plain pair.
    pub fn note(&self) -> Option<String> {
        let mut parts = Vec::new();
        if self.approved {
            parts.push("godkänd efter prov".to_owned());
        }
        if self.reasons() {
            parts.push(crate::status::reasoning_label(self.reasoning.as_deref().unwrap_or_default()));
        }
        if let Some(tasks) = self.tasks.as_ref().filter(|tasks| tasks.len() < TASKS.len()) {
            let names: Vec<&str> = TASKS.iter().filter(|(id, _)| tasks.iter().any(|task| task == id)).map(|(_, label)| *label).collect();
            parts.push(format!("går bara att välja för {}", names.join(" och ")));
        }
        (!parts.is_empty()).then(|| {
            let text = parts.join(" · ");
            let mut characters = text.chars();
            characters.next().map(|first| first.to_uppercase().chain(characters).collect()).unwrap_or_default()
        })
    }

    /// The tasks "Prova" sends a call for, as `mio-gateway prova` does: those the pair may serve,
    /// and only `lesson` for a pair that reasons.
    fn trial_tasks(&self) -> Vec<&'static str> {
        TASKS.iter().map(|(task, _)| *task).filter(|task| self.allows(task) && (!self.reasons() || *task == "lesson")).collect()
    }

    /// What pressing "Prova" sends and costs, in one sentence for the row under the pair.
    /// `chosen` gives the saved answer budget for a task, which the trial sends too (MIO-45), so
    /// the most it can cost is reckoned with it; without one, a reasoning lesson may fill its
    /// 12 000 and other answers stay short.
    pub fn trial_estimate(&self, chosen: impl Fn(&str) -> Option<u64>) -> String {
        let provider = provider_name(&self.provider);
        let tasks = self.trial_tasks();
        let input = TRIAL_INPUT_TOKENS_PER_CALL * tasks.len() as u64;
        let output: u64 = tasks
            .iter()
            .map(|task| match chosen(task) {
                Some(limit) => limit,
                None if self.reasons() && *task == "lesson" => TRIAL_REASONING_OUTPUT_TOKENS,
                None => TRIAL_OUTPUT_TOKENS_PER_CALL,
            })
            .sum();
        let calls = match tasks.len() {
            1 => "ett kort påhittat anrop".to_owned(),
            2 => "två korta påhittade anrop".to_owned(),
            3 => "tre korta påhittade anrop".to_owned(),
            count => format!("{count} korta påhittade anrop"),
        };
        let thinking = if self.reasons() { " med resonemang" } else { "" };
        let tokens = crate::format::count(input + output);
        match &self.price {
            Some(price) => {
                let cost = (input as f64 * price.input_per_million + output as f64 * price.output_per_million) / 1_000_000.0;
                let size = if cost < 0.01 { ", under en cent" } else { "" };
                format!(
                    "Går till {provider}: {calls}{thinking}, högst cirka {tokens} token. Uppskattat {}{size} (priser {}).",
                    crate::credit::dollars(cost),
                    price.as_of
                )
            }
            None => format!("Går till {provider}: {calls}{thinking}, högst cirka {tokens} token, debiteras som vanliga anrop."),
        }
    }
}

fn reviewed_price(provider: &str, model: &str) -> Option<Price> {
    REVIEWED_PRICES.iter().find(|(known, family, _, _)| *known == provider && model.starts_with(family)).map(|(_, _, input, output)| Price {
        input_per_million: *input,
        output_per_million: *output,
        as_of: REVIEWED_PRICES_AS_OF.to_owned(),
    })
}

pub fn provider_name(provider: &str) -> &str {
    match provider {
        "groq" => "Groq",
        "anthropic" => "Anthropic",
        "mistral" => "Mistral",
        "nvidia" => "NVIDIA",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "gemini" => "Google Gemini",
        "bedrock" => "Amazon Bedrock",
        other => other,
    }
}

/// The reviewed pairs (selectable, with approved candidates once `with_approved` has run) and the
/// candidates (shown, not selectable).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Catalog {
    pub reviewed: Vec<Pair>,
    pub candidates: Vec<Pair>,
    /// Candidates `MIO_APPROVED_CANDIDATES` names but whose approval does not hold for the key in
    /// the file: it was tested with a key that has since been replaced, or written before
    /// approvals carried a fingerprint. The gateway refuses them too (MIO-78).
    pub stale: Vec<Pair>,
}

impl Catalog {
    pub fn parse(json: &Value) -> Option<Self> {
        let pairs = |key: &str| -> Option<Vec<Pair>> {
            json.get(key)?
                .as_array()?
                .iter()
                .map(|pair| {
                    let text = |name: &str| pair.get(name).and_then(Value::as_str).map(str::to_owned);
                    let (provider, model) = (text("provider")?, text("model")?);
                    let listed_price = pair.get("prices").and_then(|prices| {
                        let per_million = |name: &str| prices.get(name).and_then(Value::as_f64).filter(|price| price.is_finite() && *price >= 0.0);
                        Some(Price {
                            input_per_million: per_million("inputPerMillion")?,
                            output_per_million: per_million("outputPerMillion")?,
                            as_of: prices.get("asOf").and_then(Value::as_str)?.to_owned(),
                        })
                    });
                    Some(Pair {
                        secret_variable: text("secretVariable")?,
                        temperature: text("temperature").unwrap_or_else(|| "0".to_owned()),
                        blocked: text("blocked"),
                        approved: false,
                        reasoning: text("reasoning"),
                        reasoning_levels: pair.get("reasoningLevels").and_then(Value::as_array)
                            .map(|levels| levels.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default(),
                        tasks: pair.get("tasks").and_then(Value::as_array).map(|tasks| tasks.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
                        price: listed_price.or_else(|| reviewed_price(&provider, &model)),
                        provider,
                        model,
                    })
                })
                .collect()
        };
        Some(Self { reviewed: pairs("models")?, candidates: pairs("candidates").unwrap_or_default(), stale: Vec::new() })
    }

    /// Moves the candidates `file` lists in `MIO_APPROVED_CANDIDATES` (passed a trial; the
    /// gateway then accepts them, `approved_profile` in `server/src/model_profiles.rs`) to the
    /// selectable pairs. Each keeps its `tasks`, so an approved pair that reasons stays lesson-only.
    /// An approval counts only for the key it was tested with (MIO-78). A pair approved with another
    /// key is `stale` and waits for a new trial like any other candidate, so Prova still lists it.
    pub fn with_approved(mut self, file: &GatewayFile) -> Self {
        let entries: Vec<String> = file.value(APPROVED_CANDIDATES_KEY).unwrap_or_default()
            .split(',').map(str::trim).filter(|entry| !entry.is_empty()).map(str::to_owned).collect();
        let (mut passed, mut waiting, mut stale) = (Vec::new(), Vec::new(), Vec::new());
        for pair in std::mem::take(&mut self.candidates) {
            let fingerprint = file.fingerprint(&pair.secret_variable).to_owned();
            let base = format!("{}={}", pair.provider, pair.model);
            let holds = !fingerprint.is_empty() && entries.iter().any(|entry| *entry == format!("{base}@{fingerprint}"));
            // An entry for the pair with another (or no) fingerprint is an approval that no longer
            // applies, which the panel can name and move a task off; anything else is waiting.
            let named = entries.iter().any(|entry| entry.split_once('@').map_or(entry.as_str(), |(named, _)| named) == base);
            if holds {
                passed.push(pair);
            } else {
                if named {
                    stale.push(pair.clone());
                }
                waiting.push(pair);
            }
        }
        self.candidates = waiting;
        self.stale = stale;
        self.reviewed.extend(passed.into_iter().map(|pair| Pair { blocked: None, approved: true, ..pair }));
        self
    }

    /// The pair a task can run on when the one it names is gone: the preferred pair (the default)
    /// when it may serve `task`, else the first reviewed pair that may. Only a pair whose key is in
    /// `file` counts: moving a task to one without would only change what is wrong.
    pub fn replacement_for(&self, task: &str, preferred: &(String, String), file: &GatewayFile) -> Option<&Pair> {
        let usable = |pair: &&Pair| pair.allows(task) && file.has_secret(&pair.secret_variable);
        self.find(&preferred.0, &preferred.1).filter(usable).or_else(|| self.reviewed.iter().find(usable))
    }

    pub fn find(&self, provider: &str, model: &str) -> Option<&Pair> {
        self.reviewed.iter().find(|pair| pair.is(provider, model))
    }

    /// The reviewed pairs a select offers: for one task, those allowed for it; for the default
    /// (`None`), those allowed for every task, since the default covers every task left on it.
    pub fn choices(&self, task: Option<&str>) -> Vec<&Pair> {
        self.reviewed
            .iter()
            .filter(|pair| match task {
                Some(task) => pair.allows(task),
                None => TASKS.iter().all(|(task, _)| pair.allows(task)),
            })
            .collect()
    }

    /// The providers a task row offers, in the gateway's order: those with at least one pair,
    /// selectable or waiting for a trial, allowed for `task`.
    pub fn providers_for(&self, task: &str, order: &[&'static str]) -> Vec<&'static str> {
        order
            .iter()
            .copied()
            .filter(|provider| self.reviewed.iter().chain(&self.candidates).any(|pair| pair.provider == *provider && pair.allows(task)))
            .collect()
    }

    /// The models a task row lists for one provider, in three groups: selectable (reviewed or
    /// approved), waiting for a trial, and, for OpenRouter, models it lists that nobody has
    /// reviewed. Only the first group can be chosen; the gateway refuses the others.
    pub fn model_choices(&self, task: &str, provider: &str, listed: &[String]) -> Vec<ModelChoice> {
        let selectable = self.reviewed.iter().filter(|pair| pair.provider == provider && pair.allows(task))
            .map(|pair| ModelChoice { model: pair.model.clone(), kind: ChoiceKind::Selectable, note: pair.note() });
        let waiting = self.candidates.iter().filter(|pair| pair.provider == provider && pair.allows(task))
            .map(|pair| ModelChoice { model: pair.model.clone(), kind: ChoiceKind::NeedsTrial, note: pair.note() });
        let mut choices: Vec<ModelChoice> = selectable.chain(waiting).collect();
        if provider == "openrouter" {
            let known = |model: &str| self.reviewed.iter().chain(&self.candidates).any(|pair| pair.is(provider, model));
            choices.extend(listed.iter().filter(|model| !known(model)).map(|model| ModelChoice {
                model: model.clone(),
                kind: ChoiceKind::Unreviewed,
                note: None,
            }));
        }
        choices
    }

    /// The first model a task may use from `provider`, chosen when the user switches provider.
    pub fn first_choice(&self, task: &str, provider: &str) -> Option<&Pair> {
        self.reviewed.iter().find(|pair| pair.provider == provider && pair.allows(task))
    }

    /// The "Prova" list: Mistral first (candidates before reviewed), then the rest as listed.
    pub fn trial_order(&self) -> Vec<&Pair> {
        let all: Vec<&Pair> = self.candidates.iter().chain(&self.reviewed).collect();
        let mistral = all.iter().copied().filter(|pair| pair.provider == "mistral");
        let rest = self.reviewed.iter().chain(&self.candidates).filter(|pair| pair.provider != "mistral");
        mistral.chain(rest).collect()
    }
}

/// Whether a model in a task's list can be chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceKind {
    Selectable,
    /// A candidate: selectable after a passed "Prova".
    NeedsTrial,
    /// Listed by OpenRouter but not reviewed; the gateway never runs it.
    Unreviewed,
}

impl ChoiceKind {
    /// The heading of the model list's group.
    pub fn group(self) -> &'static str {
        match self {
            Self::Selectable => "Går att välja",
            Self::NeedsTrial => "Kräver prov",
            Self::Unreviewed => "Inte granskad än",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub model: String,
    pub kind: ChoiceKind,
    pub note: Option<String>,
}

/// The model IDs in OpenRouter's public list (`GET /api/v1/models`, no key), without variants
/// such as `:batch` or `:free`, which are separate offers of the same model. Anything that is
/// not a plain model ID is skipped, so a changed answer can only shorten the list.
pub fn parse_openrouter_models(json: &Value) -> Vec<String> {
    let mut models: Vec<String> = json
        .get("data")
        .and_then(Value::as_array)
        .map(|data| {
            data.iter()
                .filter_map(|entry| entry.get("id").and_then(Value::as_str))
                .filter(|id| crate::command::is_model_name(id) && !id.contains(':') && id.contains('/'))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();
    models
}

/// `gateway.env` as the helper returns it: plain values, and secrets only as their fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct GatewayFile {
    pub values: BTreeMap<String, String>,
    /// Per secret (`is_secret_key`): `key_fingerprint` of the value when it is set, empty when it
    /// is not. The value never leaves the helper; the fingerprint is not the key and is what
    /// binds an approval to it (MIO-78).
    pub secrets: BTreeMap<String, String>,
}

impl GatewayFile {
    /// `None` when the file does not exist (the gateway is not installed).
    pub fn parse(json: &Value) -> Option<Self> {
        if json.get("exists") != Some(&Value::Bool(true)) {
            return None;
        }
        let map = |key: &str| json.get(key).and_then(Value::as_object).cloned().unwrap_or_default();
        Some(Self {
            values: map("values").into_iter().filter_map(|(key, value)| Some((key, value.as_str()?.to_owned()))).collect(),
            secrets: map("secrets").into_iter().filter_map(|(key, value)| Some((key, value.as_str()?.to_owned()))).collect(),
        })
    }

    fn value(&self, key: &str) -> Option<&str> {
        self.values.get(key).map(String::as_str)
    }

    /// The fingerprint of the secret in `key`, or `""` when it is not set.
    pub fn fingerprint(&self, key: &str) -> &str {
        self.secrets.get(key).map(String::as_str).unwrap_or("")
    }

    pub fn has_secret(&self, key: &str) -> bool {
        !self.fingerprint(key).is_empty()
    }
}

/// A number field with the gateway's own range. `optional` limits accept empty or 0 for "none".
pub struct Limit {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub min: u64,
    pub max: u64,
    pub optional: bool,
}

/// The limits the gateway reads (`server/src/config.rs`).
pub const LIMITS: [Limit; 15] = [
    Limit { key: "MIO_REQUESTS_PER_MINUTE", label: "Anrop per minut", help: "1–60. Stoppar en klient som skenar.", min: 1, max: 60, optional: false },
    Limit { key: "MIO_TOKENS_PER_MINUTE", label: "Token per minut (Groq)", help: "2 000–1 000 000, tomt eller 0 för ingen gräns. Groqs gratisnivå: 8 000.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_ANTHROPIC", label: "Token per minut (Anthropic)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_MISTRAL", label: "Token per minut (Mistral)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_NVIDIA", label: "Token per minut (NVIDIA)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_OPENAI", label: "Token per minut (OpenAI)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_OPENROUTER", label: "Token per minut (OpenRouter)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_GEMINI", label: "Token per minut (Gemini)", help: "2 000–1 000 000, tomt för ingen gräns.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_MINUTE_BEDROCK", label: "Token per minut (Bedrock)", help: "2 000–1 000 000, tomt för ingen gräns. Bedrocks kvot sätts per modell i AWS.", min: 2_000, max: 1_000_000, optional: true },
    Limit { key: "MIO_TOKENS_PER_DAY", label: "Token per dygn", help: "1–1 000 000, tomt för ingen gräns. Groqs gratisnivå: 200 000.", min: 1, max: 1_000_000, optional: true },
    Limit { key: "MIO_REQUESTS_PER_DAY", label: "Anrop per dygn", help: "1–1 000 000, tomt för ingen gräns.", min: 1, max: 1_000_000, optional: true },
    Limit { key: "MIO_LESSON_INTERVAL_SECONDS", label: "Sekunder mellan lektionsdelar", help: "60–3 600.", min: 60, max: 3_600, optional: false },
    // The gateway's OUTPUT_RANGES (MIO-45). Empty keeps each task's own budget.
    Limit { key: "MIO_MAX_OUTPUT_TOKENS_ASK", label: "Svarslängd, Frågor (token)", help: "300–4 000, tomt för gatewayens 1 200.", min: 300, max: 4_000, optional: true },
    Limit { key: "MIO_MAX_OUTPUT_TOKENS_EVERYDAY", label: "Svarslängd, Vardag (token)", help: "500–6 000, tomt för gatewayens 1 500.", min: 500, max: 6_000, optional: true },
    Limit { key: "MIO_MAX_OUTPUT_TOKENS_LESSON", label: "Svarslängd, Lektioner (token)", help: "1 200–32 000, tomt för gatewayens 3 500, eller 12 000 när modellen resonerar. Resonemanget räknas in.", min: 1_200, max: 32_000, optional: true },
];

/// Groq's budget per minute, the one limit where a missing line does not mean "none": the gateway
/// then uses the free tier's 8,000. No limit is therefore saved as 0.
const GROQ_TOKENS_KEY: &str = "MIO_TOKENS_PER_MINUTE";
const GROQ_TOKENS_WHEN_MISSING: &str = "8000";

/// The `gateway.env` key for a task's chosen answer budget.
pub fn output_tokens_key(task: &str) -> String {
    format!("MIO_MAX_OUTPUT_TOKENS_{}", task.to_uppercase())
}

/// Checks one limit as the gateway would. Spaces (thousands separators) are allowed while typing.
pub fn check_limit(limit: &Limit, text: &str) -> Result<String, String> {
    let digits: String = text.chars().filter(|character| !character.is_whitespace()).collect();
    if limit.optional && (digits.is_empty() || digits == "0") {
        return Ok(String::new());
    }
    match digits.parse::<u64>() {
        Ok(value) if (limit.min..=limit.max).contains(&value) => Ok(value.to_string()),
        _ => Err(format!("{}: {}", limit.label, limit.help)),
    }
}

/// A selection per task: `None` follows the default pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiForm {
    pub default_pair: (String, String),
    pub per_task: BTreeMap<String, (String, String)>,
    /// What the user typed, per limit key.
    pub limits: BTreeMap<String, String>,
    /// Task profile fields other than provider and model (`adapterOptions`), kept as they were.
    kept_options: BTreeMap<String, Value>,
    /// `MIO_LESSON_REASONING`: a level for a lesson model that always reasons, or empty for the
    /// level the model was reviewed at.
    pub lesson_reasoning: String,
}

/// A task `move_stale_tasks` moved, and the line that says why. A task that only follows the
/// default has no line of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    pub task: &'static str,
    pub from: (String, String),
    pub to: (String, String),
    pub line: Option<String>,
    /// The lesson level at the time. The new pair may have none, so the form drops it, and it has
    /// to come back with the pair.
    pub reasoning: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub key: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

impl AiForm {
    pub fn from_file(file: &GatewayFile) -> Self {
        let default_pair = (
            file.value("MIO_AI_PROVIDER").unwrap_or("groq").to_owned(),
            file.value("MIO_AI_MODEL").unwrap_or_default().to_owned(),
        );
        let mut per_task = BTreeMap::new();
        let mut kept_options = BTreeMap::new();
        if let Some(Value::Object(profiles)) = file.value("MIO_AI_TASK_PROFILES").and_then(|raw| serde_json::from_str(raw).ok()) {
            for (task, profile) in profiles {
                let field = |name: &str, fallback: &str| profile.get(name).and_then(Value::as_str).unwrap_or(fallback).to_owned();
                per_task.insert(task.clone(), (field("provider", &default_pair.0), field("model", &default_pair.1)));
                if let Some(options) = profile.get("adapterOptions") {
                    kept_options.insert(task, options.clone());
                }
            }
        }
        let limits = LIMITS.iter().map(|limit| {
            let missing = if limit.key == GROQ_TOKENS_KEY { GROQ_TOKENS_WHEN_MISSING } else { "" };
            (limit.key.to_owned(), file.value(limit.key).unwrap_or(missing).to_owned())
        }).collect();
        let lesson_reasoning = file.value(LESSON_REASONING_KEY).unwrap_or_default().to_owned();
        Self { default_pair, per_task, limits, kept_options, lesson_reasoning }
    }

    /// The levels the lesson row offers: the lesson pair's reviewed levels, empty when it does
    /// not reason.
    pub fn lesson_reasoning_levels<'catalog>(&self, catalog: &'catalog Catalog) -> &'catalog [String] {
        let (provider, model) = self.pair_for(REASONING_TASK);
        catalog.find(provider, model).filter(|pair| pair.reasons()).map_or(&[], |pair| &pair.reasoning_levels)
    }

    /// The level lessons run at: the chosen one, or the pair's own when none is chosen.
    pub fn lesson_reasoning_level(&self, catalog: &Catalog) -> Option<String> {
        let (provider, model) = self.pair_for(REASONING_TASK);
        let pair = catalog.find(provider, model).filter(|pair| pair.reasons())?;
        Some(if self.lesson_reasoning.is_empty() { pair.reasoning.clone()? } else { self.lesson_reasoning.clone() })
    }

    /// After the lesson model changed: a level the new model is not reviewed for goes back to
    /// the model's own, so the gateway never gets a level it would refuse. A model that only waits
    /// for a new trial keeps it: `problems` stops saving until the trial has passed.
    pub fn fit_lesson_reasoning(&mut self, catalog: &Catalog) {
        let (provider, model) = self.pair_for(REASONING_TASK);
        if catalog.stale.iter().any(|pair| pair.is(provider, model)) {
            return;
        }
        if !self.lesson_reasoning_levels(catalog).contains(&self.lesson_reasoning) {
            self.lesson_reasoning.clear();
        }
    }

    /// Moves every task that points at a pair whose approval no longer holds (the key it was tested
    /// with was replaced, MIO-78) to a pair the gateway still accepts, and says what moved and why.
    ///
    /// The gateway refuses to start when a chosen pair has no profile, so leaving the task where it
    /// was would leave a file that does not start. The default pair moves first: it is what the
    /// other tasks follow, so pinning them before it moves would pin them to a pair about to go. A
    /// task with nowhere to move stays put, and `problems` then says what is missing.
    pub fn move_stale_tasks(&mut self, catalog: &Catalog, file: &GatewayFile) -> Vec<Moved> {
        // Which tasks had a pair of their own; the rest follow the default, and a default that
        // moves takes them along without a line each.
        let own: Vec<String> = self.per_task.keys().cloned().collect();
        let mut moved = Vec::new();
        let others = TASKS.iter().map(|(task, _)| *task).filter(|task| *task != DEFAULT_TASK);
        for task in std::iter::once(DEFAULT_TASK).chain(others) {
            let current = self.pair_for(task).clone();
            let Some(stale) = catalog.stale.iter().find(|pair| pair.is(&current.0, &current.1)) else { continue };
            let Some(replacement) = catalog.replacement_for(task, &self.default_pair, file) else { continue };
            let pair = (replacement.provider.clone(), replacement.model.clone());
            let line = (task == DEFAULT_TASK || own.iter().any(|own| own == task)).then(|| {
                let label = TASKS.iter().find(|(name, _)| *name == task).map_or(task, |(_, label)| *label);
                format!(
                    "{label}: godkännandet av {} gäller inte längre, eftersom nyckeln har bytts ut sedan provet. Uppgiften kör nu {} · {}.",
                    stale.label(),
                    provider_name(&pair.0),
                    pair.1
                )
            });
            moved.push(Moved { task, from: current, to: pair.clone(), line, reasoning: self.lesson_reasoning.clone() });
            self.set_task(task, pair);
        }
        moved
    }

    /// Takes back the moves whose pair has passed a new trial, unless the user chose something else
    /// for the task in the meantime. Returns the moves that still wait for a trial.
    pub fn return_moved(&mut self, moved: &[Moved], catalog: &Catalog) -> Vec<Moved> {
        let mut waiting = Vec::new();
        for step in moved.iter().filter(|step| *self.pair_for(step.task) == step.to).cloned().collect::<Vec<_>>() {
            if catalog.find(&step.from.0, &step.from.1).is_some_and(|pair| pair.allows(step.task)) {
                let lesson_moved = *self.pair_for(REASONING_TASK) == step.to;
                self.set_task(step.task, step.from.clone());
                if lesson_moved
                    && *self.pair_for(REASONING_TASK) == step.from
                    && !self.lesson_reasoning_levels(catalog).contains(&self.lesson_reasoning)
                {
                    self.lesson_reasoning = step.reasoning;
                }
            } else {
                waiting.push(step);
            }
        }
        waiting
    }

    /// The answer budget chosen for a task, or `None` for the gateway's own.
    pub fn output_tokens(&self, task: &str) -> Option<u64> {
        let key = output_tokens_key(task);
        let limit = LIMITS.iter().find(|limit| limit.key == key)?;
        check_limit(limit, self.limits.get(&key).map(String::as_str).unwrap_or("")).ok()?.parse().ok()
    }

    /// The pair a task runs with.
    pub fn pair_for(&self, task: &str) -> &(String, String) {
        self.per_task.get(task).unwrap_or(&self.default_pair)
    }

    /// Chooses the pair for one task without moving the others. Frågor is the gateway's default
    /// (`MIO_AI_PROVIDER`, `MIO_AI_MODEL`); the other tasks follow it unless they have a task
    /// profile, so before the default changes each of them is pinned to the pair it runs with
    /// now. `task_profiles` leaves out a profile that equals the default.
    pub fn set_task(&mut self, task: &str, pair: (String, String)) {
        if task == DEFAULT_TASK {
            for (other, _) in TASKS.iter().filter(|(other, _)| *other != DEFAULT_TASK) {
                let current = self.pair_for(other).clone();
                self.per_task.insert((*other).to_owned(), current);
            }
            self.per_task.remove(DEFAULT_TASK);
            self.default_pair = pair;
        } else {
            self.per_task.insert(task.to_owned(), pair);
        }
    }

    /// `MIO_AI_TASK_PROFILES` for the current choices, or empty when every task follows the default.
    fn task_profiles(&self) -> String {
        let mut profiles = Map::new();
        for (task, _) in TASKS {
            let options = self.kept_options.get(task);
            if let Some((provider, model)) = self.per_task.get(task).filter(|pair| **pair != self.default_pair) {
                let mut profile = json!({ "provider": provider, "model": model });
                if let Some(options) = options {
                    profile["adapterOptions"] = options.clone();
                }
                profiles.insert(task.to_owned(), profile);
            } else if let Some(options) = options {
                profiles.insert(task.to_owned(), json!({ "adapterOptions": options }));
            }
        }
        if profiles.is_empty() { String::new() } else { Value::Object(profiles).to_string() }
    }

    /// Problems that stop saving, in Swedish, one per field.
    pub fn problems(&self, catalog: &Catalog, file: &GatewayFile) -> Vec<String> {
        let mut problems = Vec::new();
        for (task, label) in TASKS {
            let (provider, model) = self.pair_for(task);
            let stale = catalog.stale.iter().find(|pair| pair.is(provider, model));
            match catalog.find(provider, model) {
                None if model.is_empty() => problems.push(format!("{label}: välj en modell från {}.", provider_name(provider))),
                None if stale.is_some() => problems.push(format!(
                    "{label}: godkännandet av {} gäller inte längre, eftersom nyckeln har bytts ut sedan provet. Kör Prova med den nya nyckeln, eller välj en annan modell.",
                    stale.map(Pair::label).unwrap_or_default()
                )),
                None => problems.push(format!("{label}: {provider} · {model} är inte en granskad modell.")),
                Some(pair) if !pair.allows(task) => {
                    problems.push(format!("{label}: {} går bara att välja för en annan uppgift.", pair.label()));
                }
                Some(pair) if !file.has_secret(&pair.secret_variable) => {
                    problems.push(format!("{label}: nyckel saknas för {} ({}).", provider_name(provider), pair.secret_variable));
                }
                Some(_) => {}
            }
        }
        // The gateway ignores the level when the lesson model does not reason, so only a level a
        // reasoning model is not reviewed for stops saving.
        let levels = self.lesson_reasoning_levels(catalog);
        if !self.lesson_reasoning.is_empty() && !levels.is_empty() && !levels.contains(&self.lesson_reasoning) {
            problems.push(format!("Lektioner: resonemangsnivån {} är inte granskad för modellen.", self.lesson_reasoning));
        }
        for limit in &LIMITS {
            if let Err(message) = check_limit(limit, self.limits.get(limit.key).map(String::as_str).unwrap_or("")) {
                problems.push(message);
            }
        }
        problems
    }

    /// Every setting that differs from the file: what the preview shows and what is saved.
    pub fn changes(&self, file: &GatewayFile) -> Vec<Change> {
        let mut wanted: Vec<(String, String)> = vec![
            ("MIO_AI_PROVIDER".to_owned(), self.default_pair.0.clone()),
            ("MIO_AI_MODEL".to_owned(), self.default_pair.1.clone()),
            ("MIO_AI_TASK_PROFILES".to_owned(), self.task_profiles()),
            (LESSON_REASONING_KEY.to_owned(), self.lesson_reasoning.clone()),
        ];
        for limit in &LIMITS {
            let text = self.limits.get(limit.key).map(String::as_str).unwrap_or("");
            wanted.push((limit.key.to_owned(), check_limit(limit, text).unwrap_or_else(|_| text.to_owned())));
        }
        wanted
            .into_iter()
            .filter_map(|(key, after)| {
                if key == GROQ_TOKENS_KEY {
                    let none_is_zero = |value: &str| if value.is_empty() { "0".to_owned() } else { value.to_owned() };
                    let after = none_is_zero(&after);
                    let changed = none_is_zero(file.value(&key).unwrap_or(GROQ_TOKENS_WHEN_MISSING)) != after;
                    let before = file.value(&key).filter(|value| !value.is_empty()).map(str::to_owned);
                    return changed.then_some(Change { key, before, after: Some(after) });
                }
                let before = file.value(&key).filter(|value| !value.is_empty()).map(str::to_owned);
                let after = Some(after).filter(|value| !value.is_empty());
                (before != after).then_some(Change { key, before, after })
            })
            .collect()
    }

    /// What `mio-control-helper write installningar gateway` reads on stdin.
    pub fn request(changes: &[Change]) -> Value {
        let set: Map<String, Value> = changes.iter().filter_map(|change| Some((change.key.clone(), Value::String(change.after.clone()?)))).collect();
        let remove: Vec<Value> = changes.iter().filter(|change| change.after.is_none()).map(|change| Value::String(change.key.clone())).collect();
        json!({ "set": set, "remove": remove })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Made-up keys for the fixtures: an approval is bound to the key it was tested with, so a
    /// test that wants a valid one needs the fingerprint of a key that does not leave the test.
    const MISTRAL_TEST_KEY: &str = "prov-nyckel-mistral";
    const NVIDIA_TEST_KEY: &str = "prov-nyckel-nvidia";
    const ANTHROPIC_TEST_KEY: &str = "prov-nyckel-anthropic";
    const GROQ_TEST_KEY: &str = "prov-nyckel-groq";
    const GATEWAY_TEST_TOKEN: &str = "prov-token-gateway";

    fn set_key(file: &mut GatewayFile, variable: &str, key: &str) {
        file.secrets.insert(variable.into(), key_fingerprint(key));
    }

    /// The entry the helper writes for a passed trial on `provider`/`model` with its test key.
    fn approval(provider: &str, model: &str) -> String {
        let key = match provider {
            "nvidia" => NVIDIA_TEST_KEY,
            "anthropic" => ANTHROPIC_TEST_KEY,
            "groq" => GROQ_TEST_KEY,
            _ => MISTRAL_TEST_KEY,
        };
        format!("{provider}={model}@{}", key_fingerprint(key))
    }

    fn catalog() -> Catalog {
        Catalog::parse(&json!({ "providers": ["groq", "anthropic"],
            "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "temperature": "0" },
                { "provider": "anthropic", "model": "claude-haiku-5-5", "secretVariable": "ANTHROPIC_API_KEY", "temperature": "provider-default" }],
            "candidates": [{ "provider": "mistral", "model": "mistral-small-2603", "secretVariable": "MISTRAL_API_KEY", "blocked": "Kräver prov." }] }))
        .unwrap()
    }

    fn file() -> GatewayFile {
        GatewayFile::parse(&json!({ "exists": true,
            "values": { "MIO_AI_PROVIDER": "groq", "MIO_AI_MODEL": "qwen/qwen3.8-27b", "MIO_REQUESTS_PER_MINUTE": "10",
                "MIO_TOKENS_PER_MINUTE": "8000", "MIO_TOKENS_PER_DAY": "190000", "MIO_REQUESTS_PER_DAY": "", "MIO_LESSON_INTERVAL_SECONDS": "60", "PORT": "8787" },
            "secrets": { "GROQ_API_KEY": key_fingerprint(GROQ_TEST_KEY), "MIO_GATEWAY_TOKEN": key_fingerprint(GATEWAY_TEST_TOKEN) } }))
        .unwrap()
    }

    #[test]
    fn an_unchanged_form_changes_nothing() {
        let form = AiForm::from_file(&file());
        assert_eq!(form.changes(&file()), []);
        assert_eq!(form.problems(&catalog(), &file()), Vec::<String>::new());
        assert_eq!(catalog().candidates[0].blocked.as_deref(), Some("Kräver prov."));
    }

    #[test]
    fn a_lesson_on_another_provider_becomes_a_task_profile_and_needs_its_key() {
        let mut form = AiForm::from_file(&file());
        form.per_task.insert("lesson".into(), ("anthropic".into(), "claude-haiku-5-5".into()));
        let changes = form.changes(&file());
        assert_eq!((changes.len(), changes[0].key.as_str(), changes[0].before.as_deref()), (1, "MIO_AI_TASK_PROFILES", None));
        // Key order depends on serde_json's features in the build; the gateway parses either.
        let profiles: Value = serde_json::from_str(changes[0].after.as_deref().unwrap()).unwrap();
        assert_eq!(profiles, json!({ "lesson": { "provider": "anthropic", "model": "claude-haiku-5-5" } }));
        assert_eq!(form.problems(&catalog(), &file()), ["Lektioner: nyckel saknas för Anthropic (ANTHROPIC_API_KEY)."]);
        let mut with_key = file();
        set_key(&mut with_key, "ANTHROPIC_API_KEY", ANTHROPIC_TEST_KEY);
        assert!(form.problems(&catalog(), &with_key).is_empty());
        // Choosing the default again removes the profile.
        form.per_task.insert("lesson".into(), ("groq".into(), "qwen/qwen3.8-27b".into()));
        assert_eq!(form.changes(&file()), []);
    }

    #[test]
    fn existing_profiles_and_adapter_options_survive() {
        let mut existing = file();
        existing.values.insert("MIO_AI_TASK_PROFILES".into(), r#"{"ask":{"provider":"anthropic","model":"claude-haiku-5-5","adapterOptions":{}}}"#.into());
        let form = AiForm::from_file(&existing);
        assert_eq!(form.pair_for("ask"), &("anthropic".to_owned(), "claude-haiku-5-5".to_owned()));
        assert_eq!(form.pair_for("lesson"), &("groq".to_owned(), "qwen/qwen3.8-27b".to_owned()));
        let profiles: Value = serde_json::from_str(&form.task_profiles()).unwrap();
        assert_eq!(profiles, json!({ "ask": { "provider": "anthropic", "model": "claude-haiku-5-5", "adapterOptions": {} } }));
    }

    #[test]
    fn limits_follow_the_gateways_ranges() {
        let mut form = AiForm::from_file(&file());
        form.limits.insert("MIO_REQUESTS_PER_MINUTE".into(), "61".into());
        form.limits.insert("MIO_TOKENS_PER_DAY".into(), "150 000".into());
        form.limits.insert("MIO_TOKENS_PER_MINUTE".into(), "0".into());
        assert_eq!(form.problems(&catalog(), &file()), ["Anrop per minut: 1–60. Stoppar en klient som skenar."]);
        form.limits.insert("MIO_REQUESTS_PER_MINUTE".into(), "20".into());
        let changes = form.changes(&file());
        let keys: Vec<(&str, Option<&str>)> = changes.iter().map(|change| (change.key.as_str(), change.after.as_deref())).collect();
        assert_eq!(keys, [("MIO_REQUESTS_PER_MINUTE", Some("20")), ("MIO_TOKENS_PER_MINUTE", Some("0")), ("MIO_TOKENS_PER_DAY", Some("150000"))]);
        assert_eq!(AiForm::request(&changes), json!({ "set": { "MIO_REQUESTS_PER_MINUTE": "20", "MIO_TOKENS_PER_MINUTE": "0", "MIO_TOKENS_PER_DAY": "150000" }, "remove": [] }));
    }

    /// The gateway reads a missing Groq budget as 8,000 and an empty or 0 one as no limit.
    #[test]
    fn a_missing_groq_budget_is_shown_as_the_gateways_own() {
        let mut missing = file();
        missing.values.remove("MIO_TOKENS_PER_MINUTE");
        let mut form = AiForm::from_file(&missing);
        assert_eq!(form.limits["MIO_TOKENS_PER_MINUTE"], "8000");
        assert_eq!(form.changes(&missing), [], "opening the page changes nothing");
        form.limits.insert("MIO_TOKENS_PER_MINUTE".into(), String::new());
        assert_eq!(AiForm::request(&form.changes(&missing)), json!({ "set": { "MIO_TOKENS_PER_MINUTE": "0" }, "remove": [] }));
        for none in ["", "0"] {
            let mut unlimited = file();
            unlimited.values.insert("MIO_TOKENS_PER_MINUTE".into(), none.into());
            assert_eq!(AiForm::from_file(&unlimited).changes(&unlimited), [], "{none:?} already means no limit");
        }
    }

    #[test]
    fn an_unreviewed_choice_is_named() {
        let mut form = AiForm::from_file(&file());
        form.default_pair = ("mistral".into(), "mistral-small-2603".into());
        assert_eq!(form.problems(&catalog(), &file()).len(), 3);
        assert!(form.problems(&catalog(), &file())[0].contains("inte en granskad modell"));
        assert_eq!(GatewayFile::parse(&json!({ "exists": false })), None);
    }

    #[test]
    fn the_lesson_level_is_one_the_lesson_model_is_reviewed_for() {
        let catalog = Catalog::parse(&json!({ "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "reasoning": "off", "reasoningLevels": [] },
                { "provider": "mistral", "model": "large", "secretVariable": "GROQ_API_KEY", "reasoning": "medium", "tasks": ["lesson"],
                  "reasoningLevels": ["low", "medium", "high"] },
                { "provider": "openai", "model": "sol", "secretVariable": "GROQ_API_KEY", "reasoning": "medium", "tasks": ["lesson"],
                  "reasoningLevels": ["medium"] }] }))
        .unwrap();
        let mut form = AiForm::from_file(&file());
        // Groq does not reason: no levels, nothing to save.
        assert!(form.lesson_reasoning_levels(&catalog).is_empty());
        assert_eq!(form.lesson_reasoning_level(&catalog), None);
        form.set_task("lesson", ("mistral".into(), "large".into()));
        assert_eq!(form.lesson_reasoning_levels(&catalog), ["low", "medium", "high"]);
        assert_eq!(form.lesson_reasoning_level(&catalog).as_deref(), Some("medium"), "the model's own level until one is chosen");
        form.lesson_reasoning = "high".into();
        assert!(form.problems(&catalog, &file()).is_empty());
        let change = form.changes(&file()).into_iter().find(|change| change.key == LESSON_REASONING_KEY).unwrap();
        assert_eq!(change.after.as_deref(), Some("high"));
        // Sol is reviewed at medium only: high would be refused, so moving there drops it.
        form.set_task("lesson", ("openai".into(), "sol".into()));
        assert_eq!(form.problems(&catalog, &file()), ["Lektioner: resonemangsnivån high är inte granskad för modellen."]);
        form.fit_lesson_reasoning(&catalog);
        assert!(form.lesson_reasoning.is_empty() && form.problems(&catalog, &file()).is_empty());
        assert!(form.changes(&file()).iter().all(|change| change.key != LESSON_REASONING_KEY));
        // A level left in the file while lessons run on a model without reasoning does not stop
        // saving: the gateway ignores it.
        form.set_task("lesson", ("groq".into(), "qwen/qwen3.8-27b".into()));
        form.lesson_reasoning = "high".into();
        assert!(form.problems(&catalog, &file()).is_empty());
    }

    #[test]
    fn an_answer_budget_is_saved_per_task_within_the_gateways_range() {
        let mut form = AiForm::from_file(&file());
        assert_eq!(form.output_tokens("lesson"), None, "empty keeps the gateway's own");
        form.limits.insert(output_tokens_key("lesson"), "20 000".into());
        assert_eq!(form.output_tokens("lesson"), Some(20_000));
        let change = form.changes(&file()).into_iter().find(|change| change.key == "MIO_MAX_OUTPUT_TOKENS_LESSON").unwrap();
        assert_eq!(change.after.as_deref(), Some("20000"));
        form.limits.insert(output_tokens_key("ask"), "5000".into());
        assert_eq!(form.output_tokens("ask"), None);
        assert_eq!(form.problems(&catalog(), &file()), ["Svarslängd, Frågor (token): 300–4 000, tomt för gatewayens 1 200."]);
    }

    /// A model list from a gateway after the grilling: a reasoning pair only for lessons. The
    /// field names (`reasoning`, `tasks`, `prices`) are what the panel reads; values are made up.
    fn catalog_with_lesson_only() -> Catalog {
        Catalog::parse(&json!({ "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "reasoning": "off" },
                { "provider": "mistral", "model": "mistral-small-x", "secretVariable": "MISTRAL_API_KEY", "reasoning": "off" },
                { "provider": "mistral", "model": "mistral-large-x", "secretVariable": "MISTRAL_API_KEY", "reasoning": "high", "tasks": ["lesson"],
                  "prices": { "inputPerMillion": 0.7, "outputPerMillion": 2.1, "asOf": "2026-11-21" } }],
            "candidates": [{ "provider": "nvidia", "model": "nemotron", "secretVariable": "NVIDIA_API_KEY", "blocked": "Kräver prov." },
                { "provider": "mistral", "model": "mistral-medium-x", "secretVariable": "MISTRAL_API_KEY", "blocked": "Kräver prov." }] }))
        .unwrap()
    }

    #[test]
    fn a_lesson_only_pair_is_offered_and_accepted_only_for_lessons() {
        let catalog = catalog_with_lesson_only();
        let models = |task: Option<&str>| catalog.choices(task).iter().map(|pair| pair.model.clone()).collect::<Vec<_>>();
        assert_eq!(models(None), ["qwen/qwen3.8-27b", "mistral-small-x"]);
        assert_eq!(models(Some("ask")), ["qwen/qwen3.8-27b", "mistral-small-x"]);
        assert_eq!(models(Some("lesson")), ["qwen/qwen3.8-27b", "mistral-small-x", "mistral-large-x"]);
        let large = catalog.find("mistral", "mistral-large-x").unwrap();
        assert_eq!(large.note().as_deref(), Some("Resonerar (hög) · går bara att välja för Lektioner"));
        assert_eq!(catalog.find("mistral", "mistral-small-x").unwrap().note(), None);
        let mut with_key = file();
        set_key(&mut with_key, "MISTRAL_API_KEY", MISTRAL_TEST_KEY);
        let mut form = AiForm::from_file(&with_key);
        form.per_task.insert("lesson".into(), ("mistral".into(), "mistral-large-x".into()));
        assert!(form.problems(&catalog, &with_key).is_empty());
        form.per_task.insert("ask".into(), ("mistral".into(), "mistral-large-x".into()));
        assert_eq!(form.problems(&catalog, &with_key), ["Frågor: Mistral · mistral-large-x går bara att välja för en annan uppgift."]);
    }

    #[test]
    fn mistral_comes_first_in_the_trial_list_with_what_it_costs() {
        let catalog = catalog_with_lesson_only();
        let order: Vec<&str> = catalog.trial_order().iter().map(|pair| pair.model.as_str()).collect();
        assert_eq!(order, ["mistral-medium-x", "mistral-small-x", "mistral-large-x", "qwen/qwen3.8-27b", "nemotron"]);
        // The listed price wins over the reviewed constant; Small falls back to the constant.
        // Large reasons, so it is tried on lessons alone, with room for a full answer and its
        // thinking: 1 500 + 12 000 token, 1 500 × $0,70/M + 12 000 × $2,10/M.
        let large = catalog.find("mistral", "mistral-large-x").unwrap();
        assert_eq!(large.trial_estimate(|_| None), "Går till Mistral: ett kort påhittat anrop med resonemang, högst cirka 13\u{202F}500 token. Uppskattat $0,0262 (priser 2026-11-21).");
        let small = catalog.find("mistral", "mistral-small-x").unwrap();
        assert_eq!(small.price.as_ref().map(|price| (price.input_per_million, price.as_of.as_str())), Some((0.15, "2026-11-20")));
        assert_eq!(small.trial_estimate(|_| None), "Går till Mistral: tre korta påhittade anrop, högst cirka 6\u{202F}000 token. Uppskattat $0,0016, under en cent (priser 2026-11-20).");
        // No price known: no amount is made up.
        let groq = catalog.find("groq", "qwen/qwen3.8-27b").unwrap();
        assert_eq!(groq.trial_estimate(|_| None), "Går till Groq: tre korta påhittade anrop, högst cirka 6\u{202F}000 token, debiteras som vanliga anrop.");
        // A plain pair limited to two tasks is tried on those two.
        let two = Pair { tasks: Some(vec!["ask".into(), "lesson".into()]), ..groq.clone() };
        assert_eq!(two.trial_estimate(|_| None), "Går till Groq: två korta påhittade anrop, högst cirka 4\u{202F}000 token, debiteras som vanliga anrop.");
        // A plain pair with a saved budget may fill it too: 3 × 1 500 in, 500 + 500 + 32 000 out.
        assert_eq!(groq.trial_estimate(|task| (task == "lesson").then_some(32_000)), "Går till Groq: tre korta påhittade anrop, högst cirka 37\u{202F}500 token, debiteras som vanliga anrop.");
        // A chosen lesson budget is what a reasoning trial may use: 1 500 + 20 000 token.
        assert_eq!(large.trial_estimate(|task| (task == "lesson").then_some(20_000)), "Går till Mistral: ett kort påhittat anrop med resonemang, högst cirka 21\u{202F}500 token. Uppskattat $0,0430 (priser 2026-11-21).");
        assert_eq!(catalog.candidates[1].price.as_ref(), None, "mistral-medium has no reviewed price");
    }

    /// The panel's model list comes from `mio-gateway granskade-modeller`, run without
    /// `gateway.env`, so an approved candidate is still listed under `candidates`. Made-up names.
    fn catalog_with_candidates() -> Catalog {
        Catalog::parse(&json!({ "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "reasoning": "off" }],
            "candidates": [
                { "provider": "mistral", "model": "mistral-small-x", "secretVariable": "MISTRAL_API_KEY", "reasoning": "off",
                  "tasks": ["ask", "everyday", "lesson"], "blocked": "Kräver prov." },
                { "provider": "mistral", "model": "mistral-large-x", "secretVariable": "MISTRAL_API_KEY", "reasoning": "high",
                  "reasoningLevels": ["medium", "high"], "tasks": ["lesson"], "blocked": "Kräver prov." },
                { "provider": "nvidia", "model": "nemotron-x", "secretVariable": "NVIDIA_API_KEY", "reasoning": "off", "blocked": "Kräver prov." }] }))
        .unwrap()
    }

    fn file_with_approved(approved: &str) -> GatewayFile {
        let mut file = file();
        file.values.insert(APPROVED_CANDIDATES_KEY.into(), approved.into());
        set_key(&mut file, "MISTRAL_API_KEY", MISTRAL_TEST_KEY);
        set_key(&mut file, "NVIDIA_API_KEY", NVIDIA_TEST_KEY);
        file
    }

    #[test]
    fn an_approved_candidate_becomes_selectable_for_its_own_tasks() {
        // The helper writes `provider=model` joined by commas; spaces are tolerated as by the gateway.
        let file = file_with_approved(&format!("{}, {}", approval("mistral", "mistral-small-x"), approval("mistral", "mistral-large-x")));
        let catalog = catalog_with_candidates().with_approved(&file);
        let models = |task: Option<&str>| catalog.choices(task).iter().map(|pair| pair.model.clone()).collect::<Vec<_>>();
        assert_eq!(models(None), ["qwen/qwen3.8-27b", "mistral-small-x"]);
        assert_eq!(models(Some("everyday")), ["qwen/qwen3.8-27b", "mistral-small-x"]);
        assert_eq!(models(Some("lesson")), ["qwen/qwen3.8-27b", "mistral-small-x", "mistral-large-x"]);
        let small = catalog.find("mistral", "mistral-small-x").unwrap();
        assert_eq!((small.blocked.as_deref(), small.approved, small.note().as_deref()), (None, true, Some("Godkänd efter prov")));
        assert_eq!(catalog.find("mistral", "mistral-large-x").unwrap().note().as_deref(), Some("Godkänd efter prov · Resonerar (hög) · går bara att välja för Lektioner"));
        // The unapproved candidate stays where it was and cannot be chosen.
        assert_eq!(catalog.candidates.iter().map(|pair| pair.model.as_str()).collect::<Vec<_>>(), ["nemotron-x"]);
        assert_eq!(catalog.find("nvidia", "nemotron-x"), None);

        // A fresh install that runs Mistral: default Small, lessons on Large. Nothing to fix.
        let mut mistral = file.clone();
        mistral.values.insert("MIO_AI_PROVIDER".into(), "mistral".into());
        mistral.values.insert("MIO_AI_MODEL".into(), "mistral-small-x".into());
        mistral.values.insert("MIO_AI_TASK_PROFILES".into(), r#"{"lesson":{"provider":"mistral","model":"mistral-large-x"}}"#.into());
        let mut form = AiForm::from_file(&mistral);
        assert_eq!(form.problems(&catalog, &mistral), Vec::<String>::new());
        assert!(!form.changes(&mistral).iter().any(|change| change.key == APPROVED_CANDIDATES_KEY), "the form never rewrites the approvals");
        // Large stays lesson-only after approval.
        form.per_task.insert("ask".into(), ("mistral".into(), "mistral-large-x".into()));
        assert_eq!(form.problems(&catalog, &mistral), ["Frågor: Mistral · mistral-large-x går bara att välja för en annan uppgift."]);
    }

    #[test]
    fn an_unapproved_candidate_still_cannot_be_chosen() {
        // A Groq install switching to Mistral before any passed trial, or with another pair approved.
        for approved in ["", "nvidia=nemotron-x", "mistral=mistral-small", "mistral-small-x", "groq=mistral-small-x"] {
            let file = file_with_approved(approved);
            let catalog = catalog_with_candidates().with_approved(&file);
            assert_eq!(catalog.find("mistral", "mistral-small-x"), None, "{approved:?}");
            let mut form = AiForm::from_file(&file);
            form.default_pair = ("mistral".into(), "mistral-small-x".into());
            let problems = form.problems(&catalog, &file);
            assert_eq!(problems.len(), 3, "{approved:?}");
            assert!(problems[0].contains("inte en granskad modell"));
        }
        // Without the setting at all (an older gateway.env), nothing moves.
        assert_eq!(catalog_with_candidates().with_approved(&file()), catalog_with_candidates());
        // An approval made with another key, and one written before approvals carried a
        // fingerprint, are both refused, and the panel says why (MIO-78).
        for approved in [format!("mistral=mistral-small-x@{}", key_fingerprint("en-annan-nyckel")), "mistral=mistral-small-x".to_owned()] {
            let file = file_with_approved(&approved);
            let catalog = catalog_with_candidates().with_approved(&file);
            assert_eq!(catalog.find("mistral", "mistral-small-x"), None, "{approved:?}");
            assert_eq!(catalog.stale.iter().map(|pair| pair.model.as_str()).collect::<Vec<_>>(), ["mistral-small-x"]);
            let mut form = AiForm::from_file(&file);
            form.default_pair = ("mistral".into(), "mistral-small-x".into());
            assert!(form.problems(&catalog, &file)[0].contains("gäller inte längre"), "{approved:?}");
        }
        // Once approved, the same switch from Groq is accepted.
        let file = file_with_approved(&approval("mistral", "mistral-small-x"));
        let mut form = AiForm::from_file(&file);
        form.default_pair = ("mistral".into(), "mistral-small-x".into());
        assert!(form.problems(&catalog_with_candidates().with_approved(&file), &file).is_empty());
    }

    #[test]
    fn the_fingerprint_is_the_first_16_hex_of_the_keys_sha256() {
        // The gateway computes the same value (`key_fingerprint` in `server/src/model_profiles.rs`),
        // so this fixed vector pins both to one algorithm: an approval written here must match
        // the one it looks for.
        assert_eq!(key_fingerprint("prov-nyckel-mistral"), "cbf229b870af3c88");
        assert_eq!(key_fingerprint(""), "e3b0c44298fc1c14", "the hash of no key at all");
        assert_eq!(key_fingerprint("prov-nyckel-mistral").len(), 16);
        assert_eq!(key_fingerprint("prov-nyckel-nvidia"), "90ba49091466a48a");
    }

    #[test]
    fn a_replaced_key_takes_the_approval_with_it_and_the_task_moves_off_the_pair() {
        // Runs Mistral on both pairs, approved with a key that has since been replaced.
        let old_key = "prov-nyckel-forra";
        let mut file = file_with_approved(&format!(
            "mistral=mistral-small-x@{}, mistral=mistral-large-x@{}",
            key_fingerprint(old_key),
            key_fingerprint(old_key)
        ));
        file.values.insert("MIO_AI_PROVIDER".into(), "mistral".into());
        file.values.insert("MIO_AI_MODEL".into(), "mistral-small-x".into());
        file.values.insert("MIO_AI_TASK_PROFILES".into(), r#"{"lesson":{"provider":"mistral","model":"mistral-large-x"}}"#.into());
        let catalog = catalog_with_candidates().with_approved(&file);
        assert_eq!(catalog.stale.iter().map(|pair| pair.model.as_str()).collect::<Vec<_>>(), ["mistral-small-x", "mistral-large-x"]);
        assert_eq!(catalog.find("mistral", "mistral-small-x"), None, "the new key holds no approval");

        // Prova still lists both, so the new key can be tried.
        assert!(["mistral-small-x", "mistral-large-x"].iter().all(|model| catalog.trial_order().iter().any(|pair| pair.model == *model)));

        let mut form = AiForm::from_file(&file);
        let steps = form.move_stale_tasks(&catalog, &file);
        // Frågor and Lektioner get a line each; Vardag followed Frågor and went along silently.
        assert_eq!(steps.len(), 3, "{steps:?}");
        let moved: Vec<&String> = steps.iter().filter_map(|step| step.line.as_ref()).collect();
        assert_eq!(moved.len(), 2, "{moved:?}");
        assert!(moved[0].starts_with("Frågor: godkännandet av Mistral · mistral-small-x gäller inte längre"));
        assert!(moved[0].ends_with("Uppgiften kör nu Groq · qwen/qwen3.8-27b."), "{}", moved[0]);
        assert!(moved[1].starts_with("Lektioner: godkännandet av Mistral · mistral-large-x"), "{}", moved[1]);
        // Every task now runs the one pair the gateway still accepts, and the file would save that.
        assert_eq!(form.default_pair, ("groq".into(), "qwen/qwen3.8-27b".into()));
        assert_eq!(form.pair_for("lesson"), &("groq".into(), "qwen/qwen3.8-27b".into()));
        assert_eq!(form.pair_for("everyday"), &("groq".into(), "qwen/qwen3.8-27b".into()));
        assert!(form.problems(&catalog, &file).is_empty());
        let changes = form.changes(&file);
        let keys: Vec<&str> = changes.iter().map(|change| change.key.as_str()).collect();
        assert!(keys.contains(&"MIO_AI_PROVIDER") && keys.contains(&"MIO_AI_MODEL"), "{keys:?}");

        // The small model passes with the new key: its two tasks go back, Lektioner stays moved.
        let passed = file_with_approved(&approval("mistral", "mistral-small-x"));
        let waiting = form.return_moved(&steps, &catalog_with_candidates().with_approved(&passed));
        assert_eq!(waiting.iter().map(|step| step.task).collect::<Vec<_>>(), ["lesson"], "its own model has not been tried");
        assert_eq!(form.pair_for("ask"), &("mistral".into(), "mistral-small-x".into()));
        assert_eq!(form.pair_for("everyday"), &("mistral".into(), "mistral-small-x".into()));
        assert_eq!(form.pair_for("lesson"), &("groq".into(), "qwen/qwen3.8-27b".into()));

        // Without a key for the only other pair there is nowhere to go, so nothing moves.
        file.secrets.remove("GROQ_API_KEY");
        let mut form = AiForm::from_file(&file);
        assert!(form.move_stale_tasks(&catalog, &file).is_empty());
        assert!(form.problems(&catalog, &file)[0].contains("Kör Prova med den nya nyckeln"));
    }

    #[test]
    fn the_lesson_level_comes_back_with_its_model() {
        let approved = approval("mistral", "mistral-large-x");
        let mut file = file_with_approved(&approved);
        file.values.insert("MIO_AI_TASK_PROFILES".into(), r#"{"lesson":{"provider":"mistral","model":"mistral-large-x"}}"#.into());
        let passed = catalog_with_candidates().with_approved(&file);
        file.values.insert(LESSON_REASONING_KEY.into(), "medium".into());

        // A new key: the approval no longer holds, and the replacement does not reason.
        let mut replaced = file.clone();
        set_key(&mut replaced, "MISTRAL_API_KEY", "another-synthetic-key");
        let stale = catalog_with_candidates().with_approved(&replaced);
        let mut form = AiForm::from_file(&replaced);
        assert_eq!(form.lesson_reasoning, "medium");
        let moved = form.move_stale_tasks(&stale, &replaced);
        form.fit_lesson_reasoning(&stale);
        assert_eq!(form.lesson_reasoning, "", "the replacement has no levels");

        // The trial passes: the pair and its level are what the file says, so the level is no change to save.
        assert!(form.return_moved(&moved, &passed).is_empty());
        form.fit_lesson_reasoning(&passed);
        assert_eq!(form.lesson_reasoning, "medium");
        assert!(form.changes(&file).iter().all(|change| change.key != LESSON_REASONING_KEY), "{:?}", form.changes(&file));
    }

    #[test]
    fn a_task_with_nowhere_to_move_stays_and_the_problem_says_why() {
        // The only selectable pair serves Frågor and Vardag; the stale approval is the lesson pair.
        let catalog = Catalog::parse(&json!({ "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "reasoning": "off", "tasks": ["ask", "everyday"] }],
            "candidates": [{ "provider": "nvidia", "model": "nemotron-x", "secretVariable": "NVIDIA_API_KEY", "reasoning": "high",
                "tasks": ["lesson"], "blocked": "Kräver prov." }] }))
        .unwrap();
        let mut file = file();
        set_key(&mut file, "NVIDIA_API_KEY", NVIDIA_TEST_KEY);
        file.values.insert("MIO_AI_TASK_PROFILES".into(), r#"{"lesson":{"provider":"nvidia","model":"nemotron-x"}}"#.into());
        file.values.insert(APPROVED_CANDIDATES_KEY.into(), format!("nvidia=nemotron-x@{}", key_fingerprint("forra-nyckeln")));
        file.values.insert(LESSON_REASONING_KEY.into(), "high".into());
        let catalog = catalog.with_approved(&file);
        let mut form = AiForm::from_file(&file);
        let moved = form.move_stale_tasks(&catalog, &file);
        assert!(moved.is_empty(), "nothing may serve lessons: {moved:?}");
        form.fit_lesson_reasoning(&catalog);
        assert_eq!(form.lesson_reasoning, "high", "kept for the trial that brings the model back");
        assert_eq!(form.pair_for("lesson"), &("nvidia".into(), "nemotron-x".into()));
        assert_eq!(
            form.problems(&catalog, &file),
            ["Lektioner: godkännandet av NVIDIA · nemotron-x gäller inte längre, eftersom nyckeln har bytts ut sedan provet. Kör Prova med den nya nyckeln, eller välj en annan modell."]
        );
    }

    #[test]
    fn a_task_row_lists_selectable_then_trial_models_and_openrouters_unreviewed_ones() {
        let catalog = Catalog::parse(&json!({ "models": [
                { "provider": "groq", "model": "qwen/qwen3.8-27b", "secretVariable": "GROQ_API_KEY", "reasoning": "off" }],
            "candidates": [
                { "provider": "openrouter", "model": "openai/gpt-6-luna", "secretVariable": "OPENROUTER_API_KEY", "reasoning": "off", "blocked": "Kräver prov." },
                { "provider": "openrouter", "model": "google/gemini-3.8-flash", "secretVariable": "OPENROUTER_API_KEY", "reasoning": "medium",
                  "tasks": ["lesson"], "blocked": "Kräver prov." }] }))
        .unwrap();
        let order = ["groq", "anthropic", "openrouter"];
        assert_eq!(catalog.providers_for("ask", &order), ["groq", "openrouter"]);
        let listed = vec!["openai/gpt-6-luna".to_owned(), "x-ai/new-model".to_owned()];
        let ask = catalog.model_choices("ask", "openrouter", &listed);
        let kinds: Vec<(&str, ChoiceKind)> = ask.iter().map(|choice| (choice.model.as_str(), choice.kind)).collect();
        // The reviewed candidate is listed once; the lesson-only one is not offered for Frågor.
        assert_eq!(kinds, [("openai/gpt-6-luna", ChoiceKind::NeedsTrial), ("x-ai/new-model", ChoiceKind::Unreviewed)]);
        let lesson = catalog.model_choices("lesson", "openrouter", &[]);
        assert_eq!(lesson.len(), 2);
        // Other providers never get OpenRouter's list.
        assert_eq!(catalog.model_choices("ask", "groq", &listed).len(), 1);
        assert_eq!(catalog.first_choice("ask", "openrouter"), None, "nothing selectable until a trial passes");
        assert_eq!(catalog.first_choice("ask", "groq").map(|pair| pair.model.as_str()), Some("qwen/qwen3.8-27b"));
    }

    #[test]
    fn openrouters_public_list_keeps_plain_model_ids_only() {
        let listed = parse_openrouter_models(&json!({ "data": [
            { "id": "openai/gpt-6-luna" }, { "id": "openai/gpt-6-luna:batch" }, { "id": "qwen/qwen3.8-27b" },
            { "id": "openai/gpt-6-luna" }, { "id": "https://evil" }, { "id": "no-author" }, { "id": 7 }, {}] }));
        assert_eq!(listed, ["openai/gpt-6-luna", "qwen/qwen3.8-27b"]);
        assert!(parse_openrouter_models(&json!({ "error": "x" })).is_empty());
    }

    #[test]
    fn changing_one_task_leaves_the_others_where_they_were() {
        let file = file();
        let mut form = AiForm::from_file(&file);
        // Frågor is the default: Vardag and Lektioner stay on Groq.
        form.set_task("ask", ("anthropic".into(), "claude-haiku-5-5".into()));
        assert_eq!(form.pair_for("everyday"), &("groq".to_owned(), "qwen/qwen3.8-27b".to_owned()));
        assert_eq!(form.pair_for("lesson"), &("groq".to_owned(), "qwen/qwen3.8-27b".to_owned()));
        let profiles: Value = serde_json::from_str(&form.task_profiles()).unwrap();
        assert_eq!(profiles, json!({ "everyday": { "provider": "groq", "model": "qwen/qwen3.8-27b" },
            "lesson": { "provider": "groq", "model": "qwen/qwen3.8-27b" } }));
        // Moving Vardag to the same pair as Frågor drops its profile.
        form.set_task("everyday", ("anthropic".into(), "claude-haiku-5-5".into()));
        let profiles: Value = serde_json::from_str(&form.task_profiles()).unwrap();
        assert_eq!(profiles, json!({ "lesson": { "provider": "groq", "model": "qwen/qwen3.8-27b" } }));
    }

    #[test]
    fn a_provider_without_a_chosen_model_asks_for_one() {
        let file = file();
        let mut form = AiForm::from_file(&file);
        form.set_task("lesson", ("openai".into(), String::new()));
        let problems = form.problems(&catalog(), &file);
        assert!(problems.iter().any(|problem| problem == "Lektioner: välj en modell från OpenAI."), "{problems:?}");
    }

    #[test]
    fn every_provider_has_a_per_minute_limit_the_helper_may_write() {
        for provider in crate::command::PROVIDER_IDS.iter().filter(|provider| **provider != "groq") {
            let key = format!("MIO_TOKENS_PER_MINUTE_{}", provider.to_uppercase());
            assert!(LIMITS.iter().any(|limit| limit.key == key), "{key} has no field");
            assert!(crate::settings::SettingsFile::Gateway.writable_keys().contains(&key.as_str()), "{key} is not writable");
        }
    }
}
