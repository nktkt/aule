use crate::http::curl_request;
use aule_check::UserTypeDef;
use aule_diag::{parse_json, JsonValue};
use aule_vm::{InferRequest, Value};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub fast_model: String,
    pub reason_model: String,
    pub timeout_secs: u64,
}

impl LlmConfig {
    pub fn from_env() -> Self {
        let base_url = std::env::var("AULE_LLM_BASE_URL")
            .unwrap_or_else(|_| "https://api.deepseek.com".to_string());
        let api_key = std::env::var("DEEPSEEK_API_KEY")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                std::env::var("AULE_LLM_API_KEY")
                    .ok()
                    .filter(|s| !s.is_empty())
            });
        let fast_model = std::env::var("AULE_MODEL_FAST")
            .unwrap_or_else(|_| "deepseek-chat".to_string());
        let reason_model = std::env::var("AULE_MODEL_REASON")
            .unwrap_or_else(|_| "deepseek-reasoner".to_string());
        let timeout_secs = std::env::var("AULE_LLM_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(120);
        Self {
            base_url,
            api_key,
            fast_model,
            reason_model,
            timeout_secs,
        }
    }

    pub fn resolve_model(&self, profile: &str) -> String {
        match profile {
            "fast" | "default" => self.fast_model.clone(),
            "reason" | "reasoner" => self.reason_model.clone(),
            explicit => explicit.to_string(),
        }
    }
}

/// Calls an OpenAI-compatible Chat Completions endpoint (DeepSeek by default),
/// validates the output strictly against Aule's type schema, and retries with
/// structured error feedback up to `req.retries` times on malformed/invalid JSON.
pub fn call_deepseek_structured(
    cfg: &LlmConfig,
    req: &InferRequest,
    type_defs: &BTreeMap<String, UserTypeDef>,
) -> Result<(Value, u64), String> {
    let model_id = cfg.resolve_model(&req.model);
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));

    let schema_str = req.output_schema.to_pretty_string();
    let is_object_schema = req
        .output_schema
        .get("type")
        .and_then(|v| v.as_str())
        == Some("object");

    let mut sys_prompt = String::new();
    if let Some(user_sys) = &req.system {
        sys_prompt.push_str(user_sys);
        sys_prompt.push_str("\n\n");
    }
    sys_prompt.push_str(
        "You MUST respond with ONLY valid JSON matching the following JSON Schema (no markdown fences, no commentary):\n",
    );
    sys_prompt.push_str(&schema_str);

    let user_content = format!(
        "{}\n\nInput JSON:\n{}",
        req.prompt,
        req.input.to_pretty_string()
    );

    let mut messages = vec![
        JsonValue::object([
            ("role", JsonValue::from("system")),
            ("content", JsonValue::from(sys_prompt)),
        ]),
        JsonValue::object([
            ("role", JsonValue::from("user")),
            ("content", JsonValue::from(user_content)),
        ]),
    ];

    let max_attempts = (req.retries.max(0) as usize) + 1;
    let mut total_tokens: u64 = 0;
    let mut last_err = String::new();

    for attempt in 0..max_attempts {
        let mut payload_map = BTreeMap::new();
        payload_map.insert("model".into(), JsonValue::from(model_id.clone()));
        payload_map.insert("messages".into(), JsonValue::Array(messages.clone()));
        // Enable native JSON mode on object schemas for non-reasoner models (DeepSeek rule).
        if is_object_schema && !model_id.contains("reasoner") {
            payload_map.insert(
                "response_format".into(),
                JsonValue::object([("type", JsonValue::from("json_object"))]),
            );
            payload_map.insert("temperature".into(), JsonValue::Float(0.0));
        }

        let payload_str = JsonValue::Object(payload_map).to_compact_string();
        let mut headers = vec![("Content-Type".into(), "application/json".into())];
        if let Some(key) = &cfg.api_key {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }

        let http = curl_request("POST", &url, &headers, Some(&payload_str), cfg.timeout_secs)?;
        if http.status < 200 || http.status >= 300 {
            last_err = format!("LLM HTTP {}: {}", http.status, http.body.trim());
            if attempt + 1 < max_attempts && (http.status == 429 || http.status >= 500) {
                continue;
            }
            return Ok((Value::Result(Err(Box::new(Value::String(last_err)))), total_tokens));
        }

        let parsed_resp = parse_json(&http.body)
            .map_err(|e| format!("Failed to parse LLM API response JSON: {e}"))?;

        if let Some(tok) = parsed_resp
            .get("usage")
            .and_then(|u| u.get("total_tokens"))
            .and_then(|v| v.as_u64())
        {
            total_tokens += tok;
        }

        let raw_content = parsed_resp
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"))
            .and_then(|m| m.get("content"))
            .and_then(|s| s.as_str())
            .ok_or_else(|| format!("LLM response missing choices[0].message.content: {}", http.body))?;

        let cleaned = strip_code_fences(raw_content);
        match parse_json(cleaned).and_then(|jv| Value::from_json_typed(&jv, &req.output_type, type_defs)) {
            Ok(typed_val) => {
                return Ok((Value::Result(Ok(Box::new(typed_val))), total_tokens));
            }
            Err(validation_err) => {
                last_err = format!("Schema validation failed: {validation_err}");
                messages.push(JsonValue::object([
                    ("role", JsonValue::from("assistant")),
                    ("content", JsonValue::from(raw_content)),
                ]));
                messages.push(JsonValue::object([
                    ("role", JsonValue::from("user")),
                    (
                        "content",
                        JsonValue::from(format!(
                            "Your JSON output failed validation: {validation_err}. Reply with ONLY corrected valid JSON matching the schema."
                        )),
                    ),
                ]));
            }
        }
    }

    Ok((Value::Result(Err(Box::new(Value::String(last_err)))), total_tokens))
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(nl) => &rest[nl + 1..],
            None => rest,
        };
        if let Some(inner) = after_lang.strip_suffix("```") {
            return inner.trim();
        }
    }
    trimmed
}
