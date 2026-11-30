//! New account passwords only. Existing passwords are verified verbatim.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Strength {
    TooShort,
    TooLong,
    Low,
    Medium,
    High,
}

impl Strength {
    pub fn label(self) -> &'static str {
        match self {
            Self::High => "高",
            Self::Medium => "中",
            _ => "低",
        }
    }

    pub fn error(self) -> Option<&'static str> {
        match self {
            Self::TooShort => Some("密码至少需要 8 个字符，首尾空白不计入长度。"),
            Self::TooLong => Some("密码最多 128 字节，请缩短后重试。"),
            Self::Low => Some("密码强度低，请增加长度或混合字母、数字和符号，避开常见组合。"),
            Self::Medium | Self::High => None,
        }
    }
}

pub fn assess(password: &str) -> Strength {
    if password.len() > 128 {
        return Strength::TooLong;
    }
    let value = password.trim();
    let folded = value.to_ascii_lowercase();
    let chars: Vec<char> = folded.chars().collect();
    let n = chars.len();
    if n < 8 {
        return Strength::TooShort;
    }
    let mut unique = chars.clone();
    unique.sort_unstable();
    unique.dedup();
    let stem = folded.trim_matches(|c: char| c.is_ascii_digit() || c.is_ascii_punctuation());
    let common = matches!(
        stem,
        "password"
            | "passw0rd"
            | "p@ssword"
            | "p@ssw0rd"
            | "admin"
            | "administrator"
            | "snowrc"
            | "qwerty"
            | "qwertyuiop"
            | "abc"
            | "abcdef"
            | "letmein"
            | "welcome"
            | "iloveyou"
    );
    let reverse: String = chars.iter().rev().collect();
    let sequence = [
        "01234567890123456789",
        "abcdefghijklmnopqrstuvwxyz",
        "qwertyuiop",
        "asdfghjkl",
        "zxcvbnm",
        "1qaz2wsx3edc4rfv",
    ]
    .iter()
    .any(|row| row.contains(&folded) || row.contains(&reverse));
    let repeats = (1..=n / 2).any(|period| chars[period..] == chars[..n - period]);
    if unique.len() < 5 || common || sequence || repeats {
        return Strength::Low;
    }
    let mut groups = [false; 5];
    for c in value.chars().filter(|c| !c.is_whitespace()) {
        let group = match c {
            'a'..='z' => 0,
            'A'..='Z' => 1,
            '0'..='9' => 2,
            c if c.is_ascii_punctuation() => 3,
            _ => 4,
        };
        groups[group] = true;
    }
    let count = groups.iter().filter(|&&present| present).count();
    if (n >= 12 && count >= 3 && unique.len() >= 8) || (n >= 20 && unique.len() >= 10) {
        Strength::High
    } else if count >= 2 || (n >= 14 && unique.len() >= 8) {
        Strength::Medium
    } else {
        Strength::Low
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_new_passwords_with_the_web_fixtures() {
        let cases: Vec<(String, String)> =
            serde_json::from_str(include_str!("../tests/password-strength.json")).unwrap();
        for (password, expected) in cases {
            assert_eq!(format!("{:?}", assess(&password)), expected);
        }
        assert_eq!(assess(&"山".repeat(43)), Strength::TooLong);
    }
}
