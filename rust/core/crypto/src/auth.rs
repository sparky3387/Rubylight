//! Hashed API tokens with exact, method-specific scopes and compatible state.
use anyhow::{Result, bail};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Serialize, Deserialize)]
pub struct Scope {
    pub path: String,
    pub methods: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Token {
    pub hash: String,
    pub username: String,
    pub created_at: Value,
    pub scopes: Vec<Scope>,
}
pub fn read(document: &Value) -> Result<Vec<Token>> {
    let value = &document["root"]["api_tokens"];
    if value.is_null() || value == "" {
        return Ok(vec![]);
    }
    Ok(serde_json::from_value(value.clone())?)
}
fn pattern(path: &str) -> Result<Regex> {
    if path.len() > 512 {
        bail!("API scope path is too long");
    }
    Ok(Regex::new(&format!("^(?:{path})$"))?)
}
pub fn permits(tokens: &[Token], secret: &str, username: &str, path: &str, method: &str) -> bool {
    if secret.len() > 256 || secret.is_empty() || tokens.is_empty() {
        return false;
    }
    let digest = crate::crypto::hash(secret.as_bytes());
    tokens.iter().any(|t| {
        crate::crypto::digest_matches(&digest, &t.hash)
            && t.username.eq_ignore_ascii_case(username)
            && t.scopes.iter().any(|s| {
                s.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
                    && pattern(&s.path).is_ok_and(|re| re.is_match(path))
            })
    })
}

struct CompiledScope {
    regex: Regex,
    methods: Vec<String>,
}

struct CompiledToken {
    hash: Option<[u8; 32]>,
    username: String,
    scopes: Vec<CompiledScope>,
}

/// Pre-filtered, pre-compiled token set for fast per-request Bearer authorization.
pub struct CompiledTokens(Vec<CompiledToken>);

impl CompiledTokens {
    /// Compile `tokens` restricted to currently offered `catalog` scopes and methods.
    pub fn new(tokens: &[Token], catalog: &[Scope]) -> Self {
        let compiled = tokens
            .iter()
            .map(|t| {
                let scopes = t
                    .scopes
                    .iter()
                    .filter_map(|scope| {
                        let offered = catalog.iter().find(|o| o.path == scope.path)?;
                        let methods: Vec<String> = scope
                            .methods
                            .iter()
                            .filter(|m| offered.methods.iter().any(|o| o.eq_ignore_ascii_case(m)))
                            .cloned()
                            .collect();
                        if methods.is_empty() {
                            return None;
                        }
                        let regex = pattern(&scope.path).ok()?;
                        Some(CompiledScope { regex, methods })
                    })
                    .collect();
                CompiledToken {
                    hash: crate::crypto::decode_hash_hex(&t.hash),
                    username: t.username.clone(),
                    scopes,
                }
            })
            .collect();
        Self(compiled)
    }

    /// Check whether `secret` authorizes `username` for `method` `path` with zero allocations.
    pub fn permits(&self, secret: &str, username: &str, path: &str, method: &str) -> bool {
        if secret.len() > 256 || secret.is_empty() || self.0.is_empty() {
            return false;
        }
        let digest = crate::crypto::hash(secret.as_bytes());
        let mut legacy = digest;
        legacy.reverse();
        self.0.iter().any(|t| {
            t.hash.is_some_and(|stored| {
                crate::crypto::equal(&stored, &digest) | crate::crypto::equal(&stored, &legacy)
            }) && t.username.eq_ignore_ascii_case(username)
                && t.scopes.iter().any(|s| {
                    s.methods.iter().any(|m| m.eq_ignore_ascii_case(method))
                        && s.regex.is_match(path)
                })
        })
    }
}

pub fn issue(username: String, scopes: Vec<Scope>, catalog: &[Scope]) -> Result<(String, Token)> {
    // The offered routes grow with the host's features. A token must be able
    // to select the entire catalog without relaxing its path/method allowlist.
    if scopes.is_empty() || scopes.len() > catalog.len() {
        bail!("select between 1 and {} API scopes", catalog.len());
    }
    let mut merged: Vec<Scope> = Vec::with_capacity(scopes.len());
    for mut scope in scopes {
        let allowed = catalog
            .iter()
            .find(|s| s.path == scope.path)
            .ok_or_else(|| anyhow::anyhow!("unknown API scope"))?;
        pattern(&scope.path)?;
        if scope.methods.is_empty() {
            bail!("API scope requires a method");
        }
        for method in &mut scope.methods {
            *method = method.to_ascii_uppercase();
            if !allowed.methods.contains(method) {
                bail!("method is unavailable for this API scope");
            }
        }
        if let Some(existing) = merged.iter_mut().find(|s| s.path == scope.path) {
            existing.methods.extend(scope.methods);
            existing.methods.sort();
            existing.methods.dedup();
        } else {
            scope.methods.sort();
            scope.methods.dedup();
            merged.push(scope);
        }
    }
    let secret = hex::encode(crate::crypto::random::<32>());
    let token = Token {
        hash: hex::encode(crate::crypto::hash(secret.as_bytes())),
        username,
        created_at: json!(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs()),
        scopes: merged,
    };
    Ok((secret, token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_available_scope_survives_persistence_without_granting_other_routes() {
        let catalog: Vec<_> = (0..80)
            .map(|index| Scope {
                path: format!("/api/feature-{index}"),
                methods: vec!["GET".into(), "POST".into()],
            })
            .collect();
        let (secret, token) = issue("test".into(), catalog.clone(), &catalog).unwrap();
        let stored = serde_json::to_string(&json!({"root":{"api_tokens":[token]}})).unwrap();
        assert!(!stored.contains(&secret));
        let tokens = read(&serde_json::from_str(&stored).unwrap()).unwrap();
        assert_eq!(tokens[0].scopes.len(), catalog.len());
        for scope in &catalog {
            for method in &scope.methods {
                assert!(permits(&tokens, &secret, "test", &scope.path, method));
            }
        }
        for (path, method) in [
            ("/api/feature-79", "DELETE"),
            ("/api/feature-80", "GET"),
            ("/api/feature-79/extra", "GET"),
            ("/api/token", "POST"),
        ] {
            assert!(!permits(&tokens, &secret, "test", path, method));
        }
        let mut unknown = catalog.clone();
        unknown.last_mut().unwrap().path = "/api/.*".into();
        assert!(issue("test".into(), unknown, &catalog).is_err());
        let mut unavailable_method = catalog.clone();
        unavailable_method.last_mut().unwrap().methods = vec!["DELETE".into()];
        assert!(issue("test".into(), unavailable_method, &catalog).is_err());
        let mut excess = catalog.clone();
        excess.push(catalog[0].clone());
        assert!(issue("test".into(), excess, &catalog).is_err());
        assert!(issue("test".into(), vec![], &catalog).is_err());
    }

    #[test]
    fn scopes_cannot_escalate_or_match_neighboring_routes() {
        let scope = Scope {
            path: "/api/apps".into(),
            methods: vec!["GET".into()],
        };
        let (secret, token) = issue("test".into(), vec![scope.clone()], &[scope]).unwrap();
        assert_ne!(token.hash, secret);
        let tokens = vec![token];
        assert!(permits(&tokens, &secret, "TEST", "/api/apps", "GET"));
        assert!(!permits(&tokens, &secret, "test", "/api/apps", "POST"));
        assert!(!permits(
            &tokens,
            &secret,
            "test",
            "/api/apps/delete",
            "GET"
        ));
        assert!(!permits(&tokens, &secret, "other", "/api/apps", "GET"));
        assert!(!permits(&tokens, "forged", "test", "/api/apps", "GET"));
        let mut previous = tokens.clone();
        previous[0].hash = crate::crypto::legacy_hash(secret.as_bytes());
        assert!(permits(&previous, &secret, "TEST", "/api/apps", "GET"));
        assert!(!permits(&previous, &secret, "test", "/api/apps", "POST"));
        assert!(!permits(&previous, "forged", "test", "/api/apps", "GET"));
        let re = Scope {
            path: "/api/apps/[^/]+/cover".into(),
            methods: vec!["GET".into()],
        };
        let (_, wildcard) = issue("test".into(), vec![re.clone()], &[re]).unwrap();
        assert!(
            pattern(&wildcard.scopes[0].path)
                .unwrap()
                .is_match("/api/apps/123/cover")
        );
        assert!(
            !pattern(&wildcard.scopes[0].path)
                .unwrap()
                .is_match("/api/apps/a/b/cover")
        );
        assert!(
            issue(
                "test".into(),
                vec![Scope {
                    path: "/api/token".into(),
                    methods: vec!["POST".into()]
                }],
                &[]
            )
            .is_err()
        );
    }

    #[test]
    fn issue_dedups_duplicate_scope_paths_and_compiled_tokens_enforce_catalog() {
        let catalog = vec![
            Scope {
                path: "/api/apps".into(),
                methods: vec!["GET".into(), "POST".into()],
            },
            Scope {
                path: "/api/config".into(),
                methods: vec!["GET".into()],
            },
        ];
        let (secret, token) = issue(
            "admin".into(),
            vec![
                Scope {
                    path: "/api/apps".into(),
                    methods: vec!["post".into()],
                },
                Scope {
                    path: "/api/apps".into(),
                    methods: vec!["GET".into(), "post".into()],
                },
            ],
            &catalog,
        )
        .unwrap();
        assert_eq!(token.scopes.len(), 1);
        assert_eq!(token.scopes[0].methods, vec!["GET", "POST"]);

        // Retire POST on /api/apps and /api/config from the live catalog.
        let narrowed_catalog = vec![Scope {
            path: "/api/apps".into(),
            methods: vec!["GET".into()],
        }];
        let mut legacy = token.clone();
        legacy.hash = crate::crypto::legacy_hash(secret.as_bytes());
        let compiled = CompiledTokens::new(&[token, legacy], &narrowed_catalog);
        assert!(compiled.permits(&secret, "ADMIN", "/api/apps", "GET"));
        assert!(!compiled.permits(&secret, "admin", "/api/apps", "POST"));
        assert!(!compiled.permits(&secret, "admin", "/api/config", "GET"));
        assert!(!compiled.permits("forged", "admin", "/api/apps", "GET"));
        assert!(!compiled.permits("", "admin", "/api/apps", "GET"));
    }

    #[test]
    fn compiled_tokens_filter_catalog_methods_case_insensitively() {
        let secret = "legacy-secret-token";
        let legacy_token = Token {
            hash: hex::encode(crate::crypto::hash(secret.as_bytes())),
            username: "admin".into(),
            created_at: json!(0),
            scopes: vec![Scope {
                path: "/api/apps".into(),
                methods: vec!["get".into(), "Post".into(), "delete".into()],
            }],
        };
        let catalog = vec![Scope {
            path: "/api/apps".into(),
            methods: vec!["GET".into(), "POST".into()],
        }];
        let compiled = CompiledTokens::new(&[legacy_token], &catalog);
        assert!(compiled.permits(secret, "admin", "/api/apps", "GET"));
        assert!(compiled.permits(secret, "admin", "/api/apps", "get"));
        assert!(compiled.permits(secret, "admin", "/api/apps", "POST"));
        assert!(!compiled.permits(secret, "admin", "/api/apps", "DELETE"));

        // Reverse case mismatch (uppercase token method vs lowercase catalog method) also matches.
        let upper_token = Token {
            hash: hex::encode(crate::crypto::hash(secret.as_bytes())),
            username: "admin".into(),
            created_at: json!(0),
            scopes: vec![Scope {
                path: "/api/apps".into(),
                methods: vec!["GET".into()],
            }],
        };
        let lower_catalog = vec![Scope {
            path: "/api/apps".into(),
            methods: vec!["get".into()],
        }];
        let compiled_lower = CompiledTokens::new(&[upper_token], &lower_catalog);
        assert!(compiled_lower.permits(secret, "admin", "/api/apps", "GET"));
    }
}
