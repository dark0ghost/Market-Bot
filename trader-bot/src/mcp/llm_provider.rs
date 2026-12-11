#[allow(async_fn_in_trait)]
pub trait LlmProvider<T, E> {
    async fn send_message(&self, text: String) -> Result<T, E>;
}

/// Slice out the outermost `{...}` block of an LLM reply.
///
/// Models wrap their JSON in prose, fences or apologies, so callers cannot feed the
/// raw reply to serde. Every caller used to slice by hand with
/// `find('{').unwrap_or(0)..=rfind('}').unwrap_or(len)`, which panics on a reply
/// with no braces (the range runs one past the end) and on non-ASCII prose (the
/// index is not a char boundary).
pub fn extract_json_block(content: &str) -> anyhow::Result<&str> {
    let start = content
        .find('{')
        .ok_or_else(|| anyhow::anyhow!("No JSON object in LLM response"))?;
    let end = content
        .rfind('}')
        .ok_or_else(|| anyhow::anyhow!("No closing brace in LLM response"))?;
    if start > end {
        anyhow::bail!("Invalid JSON in LLM response: closing brace before opening brace");
    }
    Ok(&content[start..=end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_a_bare_object() {
        assert_eq!(extract_json_block(r#"{"a":1}"#).unwrap(), r#"{"a":1}"#);
    }

    #[test]
    fn strips_surrounding_prose_and_fences() {
        let reply = "Sure! Here you go:\n```json\n{\"action\":\"BUY\"}\n```\nHope that helps.";
        assert_eq!(extract_json_block(reply).unwrap(), r#"{"action":"BUY"}"#);
    }

    #[test]
    fn keeps_nested_objects_whole() {
        let reply = r#"noise {"a":{"b":2}} tail"#;
        assert_eq!(extract_json_block(reply).unwrap(), r#"{"a":{"b":2}}"#);
    }

    #[test]
    fn rejects_a_reply_without_json() {
        assert!(extract_json_block("").is_err());
        assert!(extract_json_block("I cannot answer that").is_err());
        // Non-ASCII prose used to panic here on a non-char-boundary index.
        assert!(extract_json_block("Не могу ответить").is_err());
    }

    #[test]
    fn rejects_a_truncated_object() {
        assert!(extract_json_block(r#"{"action":"BUY""#).is_err());
    }

    #[test]
    fn rejects_braces_in_the_wrong_order() {
        assert!(extract_json_block("} then {").is_err());
    }
}
