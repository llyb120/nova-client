// A CLI model ID is a single argument. Never accept a flag, another command
// or trailing prompt text. Namespaced IDs are valid.
pub(super) fn command(model: &str) -> Option<String> {
    let valid = model.len() <= 512
        && model.chars().next().is_some_and(char::is_alphanumeric)
        && model
            .chars()
            .all(|c| c.is_alphanumeric() || "._-/:@+".contains(c));
    valid.then(|| format!("/model {model}"))
}

// Use the CLI catalog for aliases and optional thought levels. Exact IDs win
// over presentation strings, and a shared label cannot confirm a switch.
pub(super) fn matches(
    model: &str,
    label: &str,
    options: &[(&str, &str)],
    levels: &[(&str, &str)],
) -> bool {
    fn key(s: &str) -> String {
        s.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect()
    }
    if options.iter().any(|(id, _)| *id == label) {
        return model == label;
    }
    let actual = key(label);
    if actual.is_empty() {
        return false;
    }
    let is_match = |raw: &str| {
        let base = key(raw);
        !base.is_empty()
            && actual.strip_prefix(&base).is_some_and(|suffix| {
                suffix.is_empty()
                    || levels
                        .iter()
                        .any(|(id, name)| key(id) == suffix || key(name) == suffix)
            })
    };
    let mut found = is_match(model);
    for &(id, name) in options {
        if is_match(id) || is_match(name) {
            if id != model {
                return false;
            }
            found = true;
        }
    }
    found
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
        let levels = [("high", "High"), ("xhigh", "XHigh")];
        let check = |model, label| matches(model, label, &[], &levels);
        assert!(check("gemini-4-neon-xhigh", "Gemini 4 Neon (XHigh)"));
        assert!(check("gemini-4-neon", "Gemini 4 Neon (High)"));
        assert!(!check("gemini-4-neon-high", "Gemini 4 Neon (XHigh)"));
        assert!(!check("gemini-4-neon-high", "Gemini 4 Helium (High)"));
        assert!(!check("gemini-4-neon-high", "Gemini 4 Neon"));
    }

    #[test]
    fn catalog_is_authoritative_for_names_and_levels() {
        let id = "lab/series:v3@2026";
        assert_eq!(command(id).unwrap(), format!("/model {id}"));
        let options = [(id, "新星"), ("a", "同名"), ("b", "同名")];
        let levels = [("turbo", "急速")];
        assert!(matches(id, "新星", &options, &levels));
        assert!(matches(id, "新星 (急速)", &options, &levels));
        assert!(!matches(id, "新星 (High)", &options, &levels));
        assert!(!matches("a", "同名", &options, &levels));
        assert!(matches("b", "b", &options, &levels));
    }
}
