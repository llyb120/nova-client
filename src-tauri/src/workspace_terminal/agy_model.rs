// Exactly one CLI argument. Extra words would turn /model into a prompt.
pub(super) fn command(model: &str) -> Option<String> {
    let valid = model.len() <= 120
        && model
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
    valid.then(|| format!("/model {model}"))
}

pub(super) fn matches(model: &str, label: &str) -> bool {
    fn key(s: &str) -> String {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    }
    let expected = key(model);
    let actual = key(label);
    // A family-only selection lets the CLI choose its effort. A requested
    // effort, on the other hand, must match exactly (high vs xhigh).
    !expected.is_empty()
        && actual.strip_prefix(&expected).is_some_and(|suffix| {
            matches!(
                suffix,
                "" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_never_accepts_a_prompt_or_an_option() {
        assert_eq!(
            command("gemini-4-neon-high").as_deref(),
            Some("/model gemini-4-neon-high")
        );
        for value in [
            "",
            "neon next",
            "/clear",
            "--help",
            "a\nb",
            "a\rb",
            "a\x1bm",
            "a\tb",
        ] {
            assert!(command(value).is_none());
        }
    }

    #[test]
    fn acknowledgement_preserves_family_and_effort() {
        assert!(matches("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"));
        assert!(matches("gemini-4-neon", "Gemini 4 Neon (High)"));
        assert!(!matches("gemini-4-neon-high", "Gemini 4 Neon (XHigh)"));
        assert!(!matches("gemini-4-neon-high", "Gemini 4 Helium (High)"));
        assert!(!matches("gemini-4-neon-high", "Gemini 4 Neon"));
    }
}
