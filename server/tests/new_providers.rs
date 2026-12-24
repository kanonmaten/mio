//! Anthropic (reviewed), Mistral, NVIDIA NIM, OpenAI, OpenRouter, Gemini and Bedrock (candidates)
//! without network: request shape, answers, refusals, cut-off and too-large requests, errors, and the
//! per-provider budget.

mod common;

use common::{TOKEN, env};
use mio_gateway::adapters::{
    ANTHROPIC_VERSION, Finish, build_for_profile, build_provider_request, normalize_provider_error, normalize_provider_response,
};
use mio_gateway::config::{Config, load_config};
use mio_gateway::model_profiles::key_fingerprint;
use mio_gateway::generation::fit_to_minute_budget;
use mio_gateway::model_profiles::{Incompatible, candidate_profile, provider_profile};
use mio_gateway::status::gateway_status_v2;
use mio_gateway::task_profiles::resolve_task_profile;
use mio_gateway::tasks::{Mode, create_task_request};
use serde_json::{Value, json};

const HAIKU: &str = "claude-haiku-5-5";
const ANTHROPIC_KEY: &str = "fixture-anthropic-key";
const ID: &str = "00000000-0000-0000-0000-000000000001:0";

fn payload() -> Value {
    json!({ "mode": "ask", "question": "Vad ska jag göra till fredag?", "timeZone": "Europe/Stockholm",
        "excerpts": [{ "id": ID, "occurredAt": "2026-09-28T08:00:00Z", "text": "Gör uppgift 7 till fredag." }] })
}

fn anthropic_config() -> Config {
    load_config(&env(&[("MIO_AI_PROVIDER", "anthropic"), ("MIO_AI_MODEL", HAIKU), ("ANTHROPIC_API_KEY", ANTHROPIC_KEY),
        ("GROQ_API_KEY", "must-not-use-groq-key"), ("MIO_GATEWAY_TOKEN", TOKEN)])).unwrap()
}

fn message(stop_reason: &str, content: Value) -> Value {
    json!({ "id": "msg_01", "type": "message", "role": "assistant", "model": HAIKU, "content": content,
        "stop_reason": stop_reason, "usage": { "input_tokens": 120, "output_tokens": 30 } })
}

#[test]
fn anthropic_request_disables_thinking_enforces_the_schema_and_sends_no_temperature() {
    let config = anthropic_config();
    assert_eq!(config.api_key, ANTHROPIC_KEY);
    for mode in [Mode::Ask, Mode::Analyze, Mode::Lesson] {
        let generation = create_task_request(mode, &payload());
        let request = build_provider_request(&config, &generation).unwrap();
        assert_eq!(request.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(request.header("x-api-key"), Some(ANTHROPIC_KEY));
        assert_eq!(request.header("anthropic-version"), Some(ANTHROPIC_VERSION));
        assert_eq!(request.header("Authorization"), None);
        let body = &request.body;
        assert_eq!(body["model"], HAIKU);
        assert_eq!(body["thinking"], json!({ "type": "disabled" }));
        // Disabled thinking is refused above effort high; medium is set explicitly.
        assert_eq!(body["output_config"]["effort"], "medium");
        assert_eq!(body["output_config"]["format"]["type"], "json_schema");
        assert_eq!(body["output_config"]["format"]["schema"], generation.structured_output["schema"]);
        assert_eq!(body["stream"], false);
        for absent in ["temperature", "top_p", "top_k", "tools", "tool_choice", "response_format", "reasoning_effort"] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
        // System text goes apart from the turns, and the first turn is the user's.
        assert!(body["system"].as_str().is_some_and(|system| !system.is_empty()));
        assert!(body["messages"].as_array().unwrap().iter().all(|turn| turn["role"] != "system"));
        assert_eq!(body["messages"][0]["role"], "user");
        let serialized = format!("{request:?} {config:?}");
        assert!(!serialized.contains(ANTHROPIC_KEY) && !body.to_string().contains(ANTHROPIC_KEY));
        assert!(!body.to_string().contains("must-not-use-groq-key"));
    }
}

#[test]
fn anthropic_answers_refusals_cut_offs_thinking_and_tools() {
    let profile = provider_profile("anthropic", HAIKU, None).unwrap();
    let read = |data: &Value| normalize_provider_response(data, &profile, &|name| (name == "request-id").then(|| "req_01".to_owned()));
    let answer = read(&message("end_turn", json!([{ "type": "text", "text": "{\"answer\":\"Uppgift 7.\"}" }]))).unwrap();
    assert_eq!((answer.finish, answer.text.as_deref()), (Finish::Completed, Some("{\"answer\":\"Uppgift 7.\"}")));
    let usage = answer.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.total_tokens), (Some(120), Some(30), Some(150)));
    assert_eq!(answer.provenance.unwrap().request_id.as_deref(), Some("req_01"));
    // A classifier refusal is HTTP 200 with stop_reason refusal, with empty or partial content.
    for content in [json!([]), json!([{ "type": "text", "text": "Jag kan inte" }])] {
        let refused = read(&message("refusal", content)).unwrap();
        assert_eq!((refused.finish, refused.refusal, refused.text), (Finish::Refused, true, None));
    }
    assert_eq!(read(&message("max_tokens", json!([{ "type": "text", "text": "{\"answ" }]))).unwrap().finish, Finish::Truncated);
    // Thinking that comes back anyway breaks the reasoning-off contract.
    let thinking = message("end_turn", json!([{ "type": "thinking", "thinking": "", "signature": "x" }, { "type": "text", "text": "{}" }]));
    assert_eq!(read(&thinking).unwrap_err().0, "provider_parameters");
    for bad in [
        message("tool_use", json!([{ "type": "tool_use", "id": "t", "name": "x", "input": {} }])),
        message("pause_turn", json!([{ "type": "text", "text": "{}" }])),
        message("end_turn", json!([{ "type": "text", "text": "{}" }, { "type": "text", "text": "{}" }])),
        message("end_turn", json!([{ "type": "text", "text": "  " }])),
        json!({ "type": "error", "error": { "type": "overloaded_error" } }),
    ] {
        assert_eq!(read(&bad).unwrap_err().0, "provider_invalid_response", "{bad}");
    }
}

#[test]
fn anthropic_errors_map_to_mios_categories() {
    let error = |kind: &str| json!({ "type": "error", "error": { "type": kind, "message": "provider text never leaves" } });
    let category = |status: u16, kind: &str| normalize_provider_error(status, Some(&error(kind)), None, 0).category;
    assert_eq!(category(401, "authentication_error"), "provider_authentication");
    assert_eq!(category(403, "permission_error"), "provider_account");
    assert_eq!(category(404, "not_found_error"), "provider_model_unavailable");
    assert_eq!(category(429, "rate_limit_error"), "provider_quota");
    // Too large is never a reason to wait: the app shrinks or splits the work.
    assert_eq!(category(413, "request_too_large"), "provider_request_too_large");
    assert_eq!(category(400, "invalid_request_error"), "provider_parameters");
    // Overloaded is temporary infrastructure, eligible for the one identical retry.
    assert_eq!(category(529, "overloaded_error"), "provider_infrastructure");
    assert_eq!(normalize_provider_error(429, Some(&error("rate_limit_error")), Some("12"), 0).retry_after, Some(12));
}

#[test]
fn only_haiku_55_is_reviewed_at_anthropic() {
    for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-4-5", "claude-haiku-5-5-20260101", "claude-fable-5-2"] {
        assert_eq!(provider_profile("anthropic", model, None), Err(Incompatible::Model), "{model}");
    }
    assert!(!provider_profile("anthropic", HAIKU, None).unwrap().temperature);
    assert!(provider_profile("groq", "qwen/qwen3.8-27b", None).unwrap().temperature);
}

#[test]
fn candidates_are_refused_until_a_live_test_is_approved() {
    for (provider, model) in [("mistral", "mistral-small-2603"), ("nvidia", "qwen/qwen3.8-27b")] {
        assert_eq!(provider_profile(provider, model, None), Err(Incompatible::Model), "{provider} {model}");
        let candidate = candidate_profile(provider, model).unwrap();
        assert_eq!(candidate.contract_review.status, "candidate");
        let config = load_config(&env(&[("MIO_AI_PROVIDER", provider), ("MIO_AI_MODEL", model),
            ("MISTRAL_API_KEY", "fixture-mistral"), ("NVIDIA_API_KEY", "fixture-nvidia"), ("MIO_GATEWAY_TOKEN", TOKEN)])).unwrap();
        assert_eq!(resolve_task_profile(&config, "ask").configuration_error, Some("provider_model_incompatible"));
    }
    // Medium 3.5 was deprecated 2026-10-31; Large 4 is a lesson-only candidate (tests/reasoning_usage.rs).
    assert!(candidate_profile("mistral", "mistral-medium-3-5").is_none());
    assert_eq!(provider_profile("mistral", "mistral-large-4-0", None), Err(Incompatible::Model));
}

#[test]
fn mistral_candidate_turns_reasoning_off_and_rejects_thinking_chunks() {
    let profile = candidate_profile("mistral", "mistral-small-2603").unwrap();
    let request = build_for_profile(profile.clone(), "fixture-mistral", &create_task_request(Mode::Ask, &payload())).unwrap();
    assert_eq!(request.url, "https://api.mistral.ai/v1/chat/completions");
    assert_eq!(request.header("Authorization"), Some("Bearer fixture-mistral"));
    assert_eq!((request.body["reasoning_effort"].clone(), request.body["temperature"].clone()), (json!("none"), json!(0)));
    assert_eq!(request.body["response_format"]["json_schema"]["strict"], true);
    let chat = |content: Value, finish: &str| json!({ "choices": [{ "finish_reason": finish, "message": { "role": "assistant", "content": content } }] });
    let read = |data: &Value| normalize_provider_response(data, &profile, &|_| None);
    assert_eq!(read(&chat(json!("{\"answer\":\"x\"}"), "stop")).unwrap().finish, Finish::Completed);
    assert_eq!(read(&chat(json!("{\"ans"), "model_length")).unwrap().finish, Finish::Truncated);
    let chunks = json!([{ "type": "thinking", "thinking": [{ "type": "text", "text": "…" }] }, { "type": "text", "text": "{}" }]);
    assert_eq!(read(&chat(chunks, "stop")).unwrap_err().0, "provider_parameters");
    assert_eq!(read(&chat(json!([{ "type": "text", "text": "{}" }]), "stop")).unwrap_err().0, "provider_invalid_response");
}

#[test]
fn nvidia_candidate_turns_thinking_off_through_the_chat_template() {
    let profile = candidate_profile("nvidia", "qwen/qwen3.8-27b").unwrap();
    let request = build_for_profile(profile, "fixture-nvidia", &create_task_request(Mode::Analyze, &payload())).unwrap();
    assert_eq!(request.url, "https://integrate.api.nvidia.com/v1/chat/completions");
    assert_eq!(request.body["chat_template_kwargs"], json!({ "enable_thinking": false }));
    assert!(request.body.get("reasoning_effort").is_none());
    assert_eq!(request.body["temperature"], 0);
}

#[test]
fn the_minute_budget_belongs_to_each_provider() {
    let config = load_config(&env(&[("MIO_AI_PROVIDER", "anthropic"), ("MIO_AI_MODEL", HAIKU), ("ANTHROPIC_API_KEY", ANTHROPIC_KEY),
        ("MIO_GATEWAY_TOKEN", TOKEN), ("MIO_TOKENS_PER_MINUTE_ANTHROPIC", "50000")])).unwrap();
    // Groq keeps its free-tier default; Anthropic gets only what is set for it.
    assert_eq!((config.minute_budget("groq"), config.minute_budget("anthropic"), config.minute_budget("mistral")), (Some(8_000), Some(50_000), None));
    let generation = create_task_request(Mode::Lesson, &payload());
    let wanted = generation.max_output_tokens;
    assert_eq!(fit_to_minute_budget(generation.clone(), "lesson", config.minute_budget("anthropic")).unwrap().max_output_tokens, wanted);
    assert_eq!(fit_to_minute_budget(generation, "lesson", config.minute_budget("mistral")).unwrap().max_output_tokens, wanted);
    let refused = load_config(&env(&[("MIO_GATEWAY_TOKEN", TOKEN), ("MIO_TOKENS_PER_MINUTE_ANTHROPIC", "10")]));
    assert!(refused.is_err(), "a budget below 2 000 is refused like Groq's");
}

#[test]
fn status_says_when_temperature_is_left_to_the_provider() {
    let status = gateway_status_v2(&anthropic_config(), None);
    for task in ["ask", "everyday", "lesson"] {
        assert_eq!(status["tasks"][task]["temperature"], "provider-default", "{task}");
        assert_eq!(status["tasks"][task]["provider"], "anthropic");
    }
    let groq = load_config(&env(&[("GROQ_API_KEY", "k"), ("MIO_AI_MODEL", "qwen/qwen3.8-27b"), ("MIO_GATEWAY_TOKEN", TOKEN)])).unwrap();
    assert!(gateway_status_v2(&groq, None)["tasks"]["ask"].get("temperature").is_none(), "Groq's status is unchanged");
}

/// The whole path through the HTTP server: sizing, headers, reading the Messages answer and
/// validating it, then a refusal, which reaches the app as a content-dependent failure.
#[tokio::test]
async fn an_ask_through_the_gateway_with_anthropic() {
    use common::{Provider, Upstream, serve};
    let mut config = anthropic_config();
    config.upstream_timeout_ms = 2_000;
    let provider = Provider::new(|index, _| {
        let reply = if index == 0 {
            message("end_turn", json!([{ "type": "text", "text": "{\"answer\":\"Procent betyder hundradelar.\"}" }]))
        } else {
            message("refusal", json!([]))
        };
        Upstream::new(200, &[("content-type", "application/json"), ("request-id", "req_ok")], reply.to_string())
    });
    let server = serve(config, &provider).await;
    let ask = json!({ "question": "Vad betyder procent?", "context": [{ "label": "Anteckning", "text": "Vi övar procent." }] });
    let response = server.post("/v1/ask", &ask).await;
    assert_eq!(response.status, 200, "{}", response.body);
    assert_eq!(response.json(), json!({ "answer": "Procent betyder hundradelar." }));
    {
        let calls = provider.calls.lock().unwrap();
        assert_eq!(calls[0].url, "https://api.anthropic.com/v1/messages");
        assert_eq!(calls[0].authorization, ANTHROPIC_KEY);
        assert!(calls[0].headers.contains(&("anthropic-version", ANTHROPIC_VERSION.to_owned())));
        let body: Value = serde_json::from_str(&calls[0].body).unwrap();
        assert!(body.get("temperature").is_none() && body["thinking"]["type"] == "disabled");
        assert!(!calls[0].body.contains(TOKEN));
    }
    let refused = server.post("/v1/ask", &ask).await;
    assert_eq!((refused.status, refused.error()), (502, "provider_refusal".to_owned()));
    // A refusal is not retried: the same text at temperature 0 would be refused again.
    assert_eq!(provider.count(), 2);
}

fn trial_answers(index: usize) -> Value {
    const OLD: &str = "00000000-0000-0000-0000-000000000001:0";
    const NEW: &str = "00000000-0000-0000-0000-000000000002:0";
    match index {
        0 => json!({ "answer": "Lånekortet och boken om fotosyntes." }),
        1 => json!({ "candidates": [{ "kind": "task", "title": "Lämna in labbrapporten", "body": "Kemi, senast fredag klockan 16.",
            "scheduledAt": null, "sourceIDs": [NEW], "evidence": "Jag måste lämna in labbrapporten i kemi senast fredag klockan 16.",
            "replacesID": null }], "highlights": [], "uncertainties": [] }),
        _ => json!({ "candidates": [{ "kind": "task", "title": "Gör uppgift 7", "body": "Till fredag.", "scheduledAt": null,
                "sourceIDs": [OLD], "evidence": "Gör uppgift 7 till fredag." }],
            "sections": [{ "heading": "Procent", "body": "Procent betyder hundradelar.\n1. 20 % är 0,20.\n2. 0,20 · 50 = 10.",
                "sourceIDs": [OLD], "evidence": "20 procent av 50 är 0,20 gånger 50 = 10." }],
            "examHints": [{ "text": "Procent betyder hundradelar.", "sourceIDs": [OLD], "evidence": "Procent betyder hundradelar, och det kommer på provet." }],
            "subject": "Matematik", "uncertainties": [] }),
    }
}

#[test]
fn a_trial_sends_one_synthetic_call_per_task_and_reports_each() {
    use common::{Link, Provider, Upstream};
    use mio_gateway::tools::trial;
    let env_file = format!("GROQ_API_KEY=gsk_fixture\nMIO_GATEWAY_TOKEN={TOKEN}\nMIO_AI_MODEL=qwen/qwen3.8-27b\n");
    let provider = Provider::new(|index, _| Upstream::completion(&trial_answers(index)));
    let answer: Value = serde_json::from_str(&trial(&env_file, "groq", "qwen/qwen3.8-27b", &Link(provider.clone())).unwrap()).unwrap();
    assert_eq!(answer["passed"], true, "{answer}");
    let tasks: Vec<(Value, Value)> = answer["tasks"].as_array().unwrap().iter().map(|task| (task["task"].clone(), task["ok"].clone())).collect();
    assert_eq!(tasks, [(json!("ask"), json!(true)), (json!("everyday"), json!(true)), (json!("lesson"), json!(true))]);
    assert_eq!(provider.count(), 3);
    // The lesson is the request the app sends: v2, with the teacher marked.
    let lesson: Value = serde_json::from_str(&provider.calls.lock().unwrap()[2].body).unwrap();
    assert!(lesson.to_string().contains("examHints"), "{lesson}");
    // The system prompt names the roles too, so only the payload shows that one was sent.
    let payload: Value = serde_json::from_str(lesson["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(payload["fragments"][0]["speakerRole"], "teacher", "{payload}");
    // A refused or invalid answer fails the trial, and no task is retried.
    let failing = Provider::new(|index, _| if index == 1 { Upstream::completion(&json!({ "nonsense": true })) } else { Upstream::completion(&trial_answers(index)) });
    let answer: Value = serde_json::from_str(&trial(&env_file, "groq", "qwen/qwen3.8-27b", &Link(failing.clone())).unwrap_err()).unwrap();
    assert_eq!((answer["passed"].clone(), answer["tasks"][1]["ok"].clone()), (json!(false), json!(false)));
    assert_eq!(failing.count(), 3);
    // A candidate can be tried; an unknown pair or a missing key cannot.
    assert!(trial(&env_file, "groq", "invented", &Link(Provider::new(|_, _| Upstream::Fail))).unwrap_err().contains("varken granskat"));
    assert!(trial(&env_file, "mistral", "mistral-small-2603", &Link(Provider::new(|_, _| Upstream::Fail))).unwrap_err().contains("MISTRAL_API_KEY"));
}

#[test]
fn an_approved_candidate_runs_and_an_unknown_approval_is_refused() {
    let base = [("MIO_AI_PROVIDER", "mistral"), ("MIO_AI_MODEL", "mistral-small-2603"), ("MISTRAL_API_KEY", "fixture-mistral"), ("MIO_GATEWAY_TOKEN", TOKEN)];
    let approval = format!("mistral=mistral-small-2603@{}", key_fingerprint("fixture-mistral"));
    let approved = load_config(&env(&[&base[..], &[("MIO_APPROVED_CANDIDATES", approval.as_str())]].concat())).unwrap();
    let resolved = resolve_task_profile(&approved, "everyday");
    assert!(resolved.configured, "{:?}", resolved.configuration_error);
    let profile = mio_gateway::config::profile(resolved.config.as_ref().unwrap()).unwrap();
    assert_eq!((profile.contract_review.status, profile.contract_review.live_tested), ("approved-after-test", true));
    // The approval belongs to the key it was tested with (MIO-78): an entry from another key, or
    // one written before the fingerprints existed, leaves the pair locked instead of passing it on.
    for stale in ["mistral=mistral-small-2603", "mistral=mistral-small-2603@0000000000000000"] {
        let config = load_config(&env(&[&base[..], &[("MIO_APPROVED_CANDIDATES", stale)]].concat())).unwrap();
        assert!(!resolve_task_profile(&config, "everyday").configured, "{stale}");
    }
    // Another candidate stays locked; a made-up approval stops the configuration.
    let other = load_config(&env(&[&base[..], &[("MIO_APPROVED_CANDIDATES", "nvidia=qwen/qwen3.8-27b")]].concat())).unwrap();
    assert!(!resolve_task_profile(&other, "ask").configured);
    assert!(load_config(&env(&[&base[..], &[("MIO_APPROVED_CANDIDATES", "groq=invented")]].concat())).is_err());
}

#[test]
fn openai_openrouter_and_gemini_stay_candidates_until_approved() {
    for (provider, model, secret) in [("openai", "gpt-6-luna", "OPENAI_API_KEY"), ("openrouter", "qwen/qwen3.8-27b", "OPENROUTER_API_KEY"),
        ("gemini", "gemini-2.5-flash-lite", "GEMINI_API_KEY")] {
        assert_eq!(provider_profile(provider, model, None), Err(Incompatible::Model), "{provider} {model}");
        assert_eq!(candidate_profile(provider, model).unwrap().contract_review.status, "candidate");
        let config = load_config(&env(&[("MIO_AI_PROVIDER", provider), ("MIO_AI_MODEL", model), (secret, "fixture-key"),
            ("GROQ_API_KEY", "must-not-use-groq-key"), ("MIO_GATEWAY_TOKEN", TOKEN)])).unwrap();
        assert_eq!(resolve_task_profile(&config, "ask").configuration_error, Some("provider_model_incompatible"));
        // Approved after a trial, the pair runs with its own provider's key.
        let approval = format!("{provider}={model}@{}", key_fingerprint("fixture-key"));
        let approved = load_config(&env(&[("MIO_AI_PROVIDER", provider), ("MIO_AI_MODEL", model), (secret, "fixture-key"),
            ("GROQ_API_KEY", "must-not-use-groq-key"), ("MIO_GATEWAY_TOKEN", TOKEN), ("MIO_APPROVED_CANDIDATES", &approval)])).unwrap();
        let resolved = resolve_task_profile(&approved, "everyday");
        assert!(resolved.configured, "{provider}: {:?}", resolved.configuration_error);
        assert_eq!(resolved.config.as_ref().unwrap().api_key, "fixture-key");
    }
    // A model the provider lists but nobody reviewed never runs, approved or not.
    assert!(candidate_profile("openai", "gpt-6.2-astra").is_none());
    assert!(candidate_profile("openrouter", "openai/gpt-6.2-astra").is_none());
    assert!(load_config(&env(&[("MIO_AI_PROVIDER", "openai"), ("MIO_AI_MODEL", "gpt-6.2-astra"), ("OPENAI_API_KEY", "fixture-key"),
        ("MIO_GATEWAY_TOKEN", TOKEN), ("MIO_APPROVED_CANDIDATES", "openai=gpt-6.2-astra")])).is_err());
}

#[test]
fn openai_candidate_turns_reasoning_off_and_sends_max_completion_tokens() {
    let profile = candidate_profile("openai", "gpt-6-luna").unwrap();
    let request = build_for_profile(profile, "fixture-openai", &create_task_request(Mode::Ask, &payload())).unwrap();
    assert_eq!(request.url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(request.header("Authorization"), Some("Bearer fixture-openai"));
    assert_eq!((request.body["reasoning_effort"].clone(), request.body["temperature"].clone()), (json!("none"), json!(0)));
    assert!(request.body["max_completion_tokens"].is_u64() && request.body.get("max_tokens").is_none());
    assert_eq!(request.body["response_format"]["json_schema"]["strict"], true);
    assert!(request.body.get("provider").is_none());
    assert_eq!(request.body["store"], false, "left out, the project's logging setting decides");
}

#[test]
fn openrouter_candidate_pins_strict_private_endpoints_and_excludes_reasoning() {
    let profile = candidate_profile("openrouter", "openai/gpt-6-luna").unwrap();
    let request = build_for_profile(profile.clone(), "fixture-openrouter", &create_task_request(Mode::Analyze, &payload())).unwrap();
    assert_eq!(request.url, "https://openrouter.ai/api/v1/chat/completions");
    assert!(request.body.get("store").is_none(), "only OpenAI's own API documents it");
    assert_eq!(request.body["provider"], json!({ "require_parameters": true, "data_collection": "deny", "zdr": true }));
    assert_eq!(request.body["reasoning"], json!({ "effort": "none", "exclude": true }));
    assert!(request.body.get("reasoning_effort").is_none() && request.body["max_tokens"].is_u64());
    // An answer that still carries reasoning breaks the reasoning-off contract.
    let answer = |message: Value| json!({ "choices": [{ "finish_reason": "stop", "message": message }] });
    let read = |data: &Value| normalize_provider_response(data, &profile, &|_| None);
    assert_eq!(read(&answer(json!({ "role": "assistant", "content": "{}" }))).unwrap().finish, Finish::Completed);
    assert_eq!(read(&answer(json!({ "role": "assistant", "content": "{}", "reasoning": "…" }))).unwrap_err().0, "provider_parameters");
    // A lesson model reasons at the reviewed level, still excluded from the answer.
    let lesson = candidate_profile("openrouter", "google/gemini-3.8-flash").unwrap();
    let request = build_for_profile(lesson, "fixture-openrouter", &create_task_request(Mode::Ask, &payload())).unwrap();
    assert_eq!(request.body["reasoning"], json!({ "effort": "medium", "exclude": true }));
}

#[test]
fn gemini_candidates_use_the_openai_compatible_endpoint_and_bind_reasoning_to_lessons() {
    let profile = candidate_profile("gemini", "gemini-2.5-flash-lite").unwrap();
    let request = build_for_profile(profile, "fixture-gemini", &create_task_request(Mode::Ask, &payload())).unwrap();
    assert_eq!(request.url, "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions");
    assert_eq!(request.body["reasoning_effort"], "none");
    // Gemini 3 cannot turn reasoning off, so 3.8 Flash may only serve lessons.
    let flash = candidate_profile("gemini", "gemini-3.8-flash").unwrap();
    assert!(flash.reasoning.reasons());
    let approved = load_config(&env(&[("MIO_AI_PROVIDER", "gemini"), ("MIO_AI_MODEL", "gemini-2.5-flash-lite"), ("GEMINI_API_KEY", "fixture-key"),
        ("MIO_GATEWAY_TOKEN", TOKEN), ("MIO_APPROVED_CANDIDATES", "gemini=gemini-2.5-flash-lite,gemini=gemini-3.8-flash"),
        ("MIO_AI_TASK_PROFILES", r#"{"ask":{"provider":"gemini","model":"gemini-3.8-flash"}}"#)]));
    assert!(approved.is_err() || !resolve_task_profile(&approved.unwrap(), "ask").configured);
}

#[test]
fn bedrock_uses_its_stockholm_openai_address_with_a_bearer_key() {
    // Not selectable until a synthetic trial passes, like every candidate.
    assert_eq!(provider_profile("bedrock", "mistral.ministral-3-14b-instruct", None), Err(Incompatible::Model));
    let profile = candidate_profile("bedrock", "mistral.ministral-3-14b-instruct").unwrap();
    let request = build_for_profile(profile, "fixture-bedrock", &create_task_request(Mode::Ask, &payload())).unwrap();
    assert_eq!(request.url, "https://bedrock-runtime.eu-north-1.amazonaws.com/openai/v1/chat/completions");
    // A Bedrock API key is a bearer token; there is no SigV4 signature and no other credential.
    assert_eq!(request.header("Authorization"), Some("Bearer fixture-bedrock"));
    assert_eq!(request.body["model"], "mistral.ministral-3-14b-instruct");
    assert_eq!(request.body["temperature"], 0);
    assert_eq!(request.body["response_format"]["type"], "json_schema");
    assert!(request.body.get("reasoning_effort").is_none());
    // gpt-oss has no documented way to turn reasoning off, so it may only serve lessons and is
    // sent at the level it was reviewed at, with no temperature.
    let lesson = candidate_profile("bedrock", "openai.gpt-oss-20b-1:0").unwrap();
    assert!(lesson.reasoning.reasons());
    let request = build_for_profile(lesson, "fixture-bedrock", &create_task_request(Mode::Lesson, &payload())).unwrap();
    assert_eq!(request.body["reasoning_effort"], "medium");
}

#[test]
fn bedrock_answers_refusals_cut_offs_and_errors() {
    // Bedrock's OpenAI-compatible endpoint answers in the chat shape its page documents; this pins
    // what those answers and HTTP errors become in Mio before any real trial (MIO-69).
    let profile = candidate_profile("bedrock", "mistral.ministral-3-14b-instruct").unwrap();
    let envelope = |finish: &str, text: &str| {
        json!({ "id": "chatcmpl_01", "model": "mistral.ministral-3-14b-instruct",
            "choices": [{ "finish_reason": finish, "message": { "role": "assistant", "content": text } }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 30, "total_tokens": 150 } })
    };
    let read = |data: &Value| normalize_provider_response(data, &profile, &|_| None);
    let answer = read(&envelope("stop", r#"{"answer":"Uppgift 7."}"#)).unwrap();
    assert_eq!((answer.finish, answer.text.as_deref()), (Finish::Completed, Some(r#"{"answer":"Uppgift 7."}"#)));
    let usage = answer.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.total_tokens), (Some(120), Some(30), Some(150)));
    assert_eq!(read(&envelope("content_filter", "")).unwrap().finish, Finish::Refused);
    assert_eq!(read(&envelope("length", r#"{"answ"#)).unwrap().finish, Finish::Truncated);
    // An unknown finish reason is never passed on, and visible thinking breaks the contract.
    assert_eq!(read(&envelope("tool_calls", "{}")).unwrap_err().0, "provider_invalid_response");
    let mut thinking = envelope("stop", "{}");
    thinking["choices"][0]["message"]["reasoning_content"] = json!("chain of thought");
    assert_eq!(read(&thinking).unwrap_err().0, "provider_parameters");
    // HTTP errors map by status like the other chat providers: the bearer key, the per-model quota
    // and a too-large request land in Mio's categories, and provider text never leaves.
    let error = || json!({ "error": { "message": "provider text never leaves" } });
    let category = |status: u16| normalize_provider_error(status, Some(&error()), None, 0).category;
    assert_eq!(category(401), "provider_authentication");
    assert_eq!(category(403), "provider_account");
    assert_eq!(category(404), "provider_model_unavailable");
    assert_eq!(category(429), "provider_quota");
    // Too large is never a reason to wait: the app shrinks or splits the work.
    assert_eq!(category(413), "provider_request_too_large");
    assert_eq!(category(400), "provider_parameters");
    assert_eq!(category(560), "provider_infrastructure");
    assert_eq!(normalize_provider_error(429, Some(&error()), Some("12"), 0).retry_after, Some(12));
}

#[test]
fn bedrock_ministral_is_reviewed_for_ask_and_everyday_only() {
    use common::{Link, Provider, Upstream};
    use mio_gateway::model_profiles::pair_tasks;
    use mio_gateway::tools::{reviewed_models, trial};
    // The catalog the panel reads says which tasks each pair may serve (MIO-76).
    let catalog: Value = serde_json::from_str(&reviewed_models()).unwrap();
    let tasks = |provider: &str, model: &str| -> Vec<String> {
        catalog["candidates"].as_array().unwrap().iter()
            .find(|entry| entry["provider"] == provider && entry["model"] == model)
            .unwrap_or_else(|| panic!("{provider} {model} saknas"))["tasks"].as_array().unwrap()
            .iter().map(|task| task.as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(tasks("bedrock", "mistral.ministral-3-14b-instruct"), ["ask", "everyday"]);
    assert_eq!(tasks("bedrock", "openai.gpt-oss-20b-1:0"), ["lesson"]);
    assert_eq!(pair_tasks("mistral", "mistral-small-2603").len(), 3);
    // The trial sends exactly the reviewed tasks: two calls, no synthetic lesson.
    let env_file = format!("BEDROCK_API_KEY=fixture-bedrock\nMIO_GATEWAY_TOKEN={TOKEN}\n");
    let provider = Provider::new(|index, _| Upstream::completion(&trial_answers(index)));
    let answer: Value = serde_json::from_str(
        &trial(&env_file, "bedrock", "mistral.ministral-3-14b-instruct", &Link(provider.clone())).unwrap()).unwrap();
    let sent: Vec<&str> = answer["tasks"].as_array().unwrap().iter().map(|task| task["task"].as_str().unwrap()).collect();
    assert_eq!(sent, ["ask", "everyday"]);
    assert_eq!(provider.count(), 2);
    // A lesson on the pair is refused instead of being sent to Bedrock.
    let approval = format!("bedrock=mistral.ministral-3-14b-instruct@{}", key_fingerprint("fixture-bedrock"));
    let config = load_config(&env(&[("MIO_AI_PROVIDER", "bedrock"), ("MIO_AI_MODEL", "mistral.ministral-3-14b-instruct"),
        ("BEDROCK_API_KEY", "fixture-bedrock"), ("MIO_GATEWAY_TOKEN", TOKEN),
        ("MIO_APPROVED_CANDIDATES", &approval)])).unwrap();
    assert_eq!(resolve_task_profile(&config, "lesson").configuration_error, Some("provider_model_incompatible"));
    assert!(resolve_task_profile(&config, "ask").configured);
}
