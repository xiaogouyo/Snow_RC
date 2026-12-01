use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
pub struct ErrorCode {
    pub code: String,
    pub title: String,
    pub reason: String,
    pub suggestion: String,
    pub category: String,
}

pub fn all() -> &'static [ErrorCode] {
    static CODES: OnceLock<Vec<ErrorCode>> = OnceLock::new();
    CODES.get_or_init(|| {
        serde_json::from_str(include_str!("error_codes.json"))
            .expect("embedded error code catalog must be valid")
    })
}

pub fn lookup(code: &str) -> &'static ErrorCode {
    all()
        .iter()
        .find(|entry| entry.code == code)
        .unwrap_or_else(|| {
            all()
                .iter()
                .find(|entry| entry.code == "RC-999")
                .expect("fallback code")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_matches_website_and_has_unique_complete_entries() {
        assert_eq!(
            include_str!("error_codes.json"),
            include_str!("../web/assets/error-codes.json")
        );
        let mut codes = std::collections::HashSet::new();
        for entry in all() {
            assert!(codes.insert(&entry.code));
            assert!(
                !entry.title.is_empty() && !entry.reason.is_empty() && !entry.suggestion.is_empty()
            );
        }
        assert_eq!(lookup("unknown").code, "RC-999");
    }
}
