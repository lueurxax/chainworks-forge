//! Attribute only provider-owned usage fields to the active prompt. Content,
//! tool payloads and unrelated JSON-RPC responses may contain identical keys.
use crate::UsageSnapshot;
use serde_json::Value;

fn session_matches(envelope: &Value, session: &str) -> bool {
    ["sessionId", "session_id"].into_iter().all(|key| {
        envelope
            .get(key)
            .is_none_or(|value| value.as_str() == Some(session))
    })
}

#[derive(Default)]
pub(super) struct PromptUsage {
    active_message: Option<String>,
    messages: std::collections::HashMap<String, UsageSnapshot>,
    message_total: UsageSnapshot,
}

impl PromptUsage {
    fn claude_usage<'a>(&mut self, message: &'a Value) -> Option<(&'a Value, Option<String>)> {
        if message
            .get("parent_tool_use_id")
            .is_some_and(|id| !id.is_null())
        {
            return None;
        }
        let message_id = |message: &Value| {
            message
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        };
        match message.get("type")?.as_str()? {
            "assistant" => {
                let body = message.get("message")?;
                Some((body.get("usage")?, message_id(body)))
            }
            "result" => Some((message.get("usage")?, None)),
            "stream_event" => {
                let event = message.get("event")?;
                match event.get("type")?.as_str()? {
                    "message_start" => {
                        let body = event.get("message")?;
                        self.active_message = message_id(body);
                        Some((body.get("usage")?, self.active_message.clone()))
                    }
                    "message_delta" => Some((event.get("usage")?, self.active_message.clone())),
                    "message_stop" => {
                        self.active_message = None;
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    pub(super) fn observe(
        &mut self,
        frame: &Value,
        session: &str,
        provider: &str,
        prompt_id: &str,
        response_id: Option<&str>,
    ) -> anyhow::Result<Option<UsageSnapshot>> {
        let Some((mut snapshot, id)) =
            self.snapshot(frame, session, provider, prompt_id, response_id)
        else {
            return Ok(None);
        };
        if let Some(id) = id {
            let previous = self.messages.entry(id).or_default();
            let total = &mut self.message_total;
            add_message_count(
                &mut previous.input_tokens,
                &mut total.input_tokens,
                &mut snapshot.input_tokens,
            )?;
            add_message_count(
                &mut previous.cached_input_tokens,
                &mut total.cached_input_tokens,
                &mut snapshot.cached_input_tokens,
            )?;
            add_message_count(
                &mut previous.output_tokens,
                &mut total.output_tokens,
                &mut snapshot.output_tokens,
            )?;
        }
        Ok(Some(snapshot))
    }

    fn snapshot(
        &mut self,
        frame: &Value,
        session: &str,
        provider: &str,
        prompt_id: &str,
        response_id: Option<&str>,
    ) -> Option<(UsageSnapshot, Option<String>)> {
        let mut message_id = None;
        let (primary, quota) = match frame.get("method") {
            Some(method) => {
                if frame.get("id").is_some() {
                    return None;
                }
                let params = frame.get("params")?;
                if !session_matches(params, session) {
                    return None;
                }
                match method.as_str()? {
                    "session/update" => {
                        let update = params.get("update")?;
                        let kind = update
                            .get("sessionUpdate")
                            .or_else(|| update.get("kind"))?
                            .as_str()?;
                        if !matches!(kind, "usage" | "usage_update") {
                            return None;
                        }
                        (
                            update.get("usage").or(Some(update)),
                            update.pointer("/_meta/quota/token_count"),
                        )
                    }
                    "_claude/sdkMessage" if provider.eq_ignore_ascii_case("claude") => {
                        let message = params.get("message")?;
                        // A provider-native ID can differ from its public ACP session ID.
                        // Older bridges send only the native ID.
                        if params.get("sessionId").is_none()
                            && params.get("session_id").is_none()
                            && !session_matches(message, session)
                        {
                            return None;
                        }
                        let (usage, id) = self.claude_usage(message)?;
                        message_id = id;
                        (Some(usage), None)
                    }
                    _ => return None,
                }
            }
            None if response_id == Some(prompt_id) && frame.get("error").is_none() => {
                let result = frame.get("result")?;
                if !session_matches(result, session) {
                    return None;
                }
                (
                    result.get("usage"),
                    result.pointer("/_meta/quota/token_count"),
                )
            }
            None => return None,
        };

        let count = |keys: &[&str]| {
            [primary, quota].into_iter().flatten().find_map(|source| {
                keys.iter().find_map(|key| {
                    let v = source.get(*key)?;
                    v.as_i64()
                        .or_else(|| v.as_str()?.parse().ok())
                        .filter(|n| *n >= 0)
                })
            })
        };
        let snapshot = UsageSnapshot {
            cost_cents: count(&["cost_cents", "costCents"]),
            input_tokens: count(&["input_tokens", "inputTokens", "token_count"]),
            cached_input_tokens: count(&[
                "cached_input_tokens",
                "cachedInputTokens",
                "cachedReadTokens",
                "cache_read_input_tokens",
            ]),
            output_tokens: count(&["output_tokens", "outputTokens"]),
            model_context_window: count(&["model_context_window", "modelContextWindow"]),
        };
        (snapshot != UsageSnapshot::default()).then_some((snapshot, message_id))
    }
}

// A stream delta and the final assistant envelope can both report the same
// message. Add only its increase to the turn; missing dimensions remain unknown.
fn add_message_count(
    previous: &mut Option<i64>,
    total: &mut Option<i64>,
    reading: &mut Option<i64>,
) -> anyhow::Result<()> {
    if let Some(current) = *reading {
        let old = previous.unwrap_or_default();
        let delta = current.saturating_sub(old).max(0);
        *total = Some(
            total
                .unwrap_or_default()
                .checked_add(delta)
                .ok_or_else(|| {
                    anyhow::anyhow!("Claude message token total exceeds supported range")
                })?,
        );
        *previous = Some(current.max(old));
    }
    *reading = *total;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognized_provider_usage_locations_preserve_dimensions() {
        let counts = json!({"inputTokens":"21","outputTokens":0,"cachedReadTokens":3,"modelContextWindow":150,"costCents":2});
        let expected = UsageSnapshot {
            input_tokens: Some(21),
            output_tokens: Some(0),
            cached_input_tokens: Some(3),
            model_context_window: Some(150),
            cost_cents: Some(2),
        };
        let check = |frame: Value, provider: &str| {
            let id = frame.get("id").and_then(Value::as_str);
            assert_eq!(
                PromptUsage::default()
                    .observe(&frame, "s", provider, "p", id)
                    .unwrap(),
                Some(expected.clone()),
                "{frame}"
            );
        };
        for update in [
            json!({"kind":"usage","usage":counts}),
            json!({"sessionUpdate":"usage_update","_meta":{"quota":{"token_count":counts}}}),
        ] {
            check(
                json!({"method":"session/update","params":{"sessionId":"s","update":update}}),
                "codex",
            );
        }
        for result in [
            json!({"usage":counts}),
            json!({"_meta":{"quota":{"token_count":counts}}}),
        ] {
            check(json!({"id":"p","result":result}), "codex");
        }
        for message in [
            json!({"type":"assistant","message":{"usage":counts}}),
            json!({"type":"result","usage":counts}),
            json!({"type":"stream_event","event":{"type":"message_start","message":{"usage":counts}}}),
            json!({"type":"stream_event","event":{"type":"message_delta","usage":counts}}),
        ] {
            check(
                json!({"method":"_claude/sdkMessage","params":{"sessionId":"s","message":message}}),
                "claude",
            );
        }
    }
}
