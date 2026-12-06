//! Hub addresses: `@role`, `human:<name>`, `grant:<name>`,
//! `session:<label>/<grant>` and `topic:<name>`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use vulcan_core::valid_hub_name;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Address {
    Role(String),
    Human(String),
    Grant(String),
    Session { label: String, grant: String },
    Topic(String),
}

impl Address {
    /// Whether the address names a person, directly or through a role.
    #[must_use]
    pub fn may_reach_human(&self) -> bool {
        matches!(self, Self::Role(_) | Self::Human(_))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Role(name) => write!(f, "@{name}"),
            Self::Human(name) => write!(f, "human:{name}"),
            Self::Grant(name) => write!(f, "grant:{name}"),
            Self::Session { label, grant } => write!(f, "session:{label}/{grant}"),
            Self::Topic(name) => write!(f, "topic:{name}"),
        }
    }
}

impl FromStr for Address {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let text = text.trim();
        let name = |value: &str, what: &str| {
            if valid_hub_name(value) {
                Ok(value.to_string())
            } else {
                Err(format!(
                    "`{text}`: the {what} must be 1–64 letters, digits, `.`, `_`, `-`, `@` or `+`"
                ))
            }
        };
        if let Some(role) = text.strip_prefix('@') {
            return Ok(Self::Role(name(role, "role")?));
        }
        let Some((scheme, rest)) = text.split_once(':') else {
            return Err(format!(
                "`{text}` is not an address: use `@role`, `human:<name>`, `grant:<name>`, `session:<label>/<grant>` or `topic:<name>`"
            ));
        };
        match scheme {
            "human" => Ok(Self::Human(name(rest, "human")?)),
            "grant" => Ok(Self::Grant(name(rest, "grant")?)),
            "topic" => Ok(Self::Topic(name(rest, "topic")?)),
            "role" => Ok(Self::Role(name(rest, "role")?)),
            "session" => {
                let Some((label, grant)) = rest.split_once('/') else {
                    return Err(format!(
                        "`{text}`: a session address names its grant too, as `session:<label>/<grant>`, because session labels are self-declared"
                    ));
                };
                Ok(Self::Session {
                    label: name(label, "session label")?,
                    grant: name(grant, "grant")?,
                })
            }
            _ => Err(format!(
                "`{text}`: unknown address kind `{scheme}`; use `@role`, `human:`, `grant:`, `session:` or `topic:`"
            )),
        }
    }
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_and_display() {
        for text in [
            "@owner",
            "human:eric",
            "grant:claude-code@normandy",
            "session:gandalf-ec/claude-code@normandy",
            "topic:coordination",
        ] {
            let address: Address = text.parse().unwrap();
            assert_eq!(address.to_string(), text);
        }
        assert_eq!(
            "role:owner".parse::<Address>().unwrap(),
            Address::Role("owner".to_string())
        );
        assert!("session:gandalf-ec"
            .parse::<Address>()
            .unwrap_err()
            .contains("self-declared"));
        assert!("eric".parse::<Address>().is_err());
        assert!("mail:eric".parse::<Address>().is_err());
        assert!("topic:a b".parse::<Address>().is_err());
        assert!(Address::Role("owner".into()).may_reach_human());
        assert!(!Address::Topic("x".into()).may_reach_human());
    }
}
