//! Which vault folders are SilverBullet spaces, and how vault paths map onto
//! space paths (`[silverbullet]` in the vault config).

use crate::config::{IntegrationConnectorConfig, VaultConfig};

/// One vault folder read as a SilverBullet space, or as a folder of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceScope {
    /// The vault folder, without surrounding slashes; empty for the whole
    /// vault.
    pub folder: String,
    /// The space folder `folder` holds, without surrounding slashes: empty
    /// for a space root, or a route profile's `remote_root`.
    pub space_folder: String,
    /// The route the scope comes from, when it is a route's `local_root`.
    pub route: Option<String>,
}

impl SpaceScope {
    /// Whether the vault path lies in this scope.
    #[must_use]
    pub fn contains(&self, vault_path: &str) -> bool {
        self.folder.is_empty()
            || vault_path
                .strip_prefix(self.folder.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
    }

    /// The space path of a vault path inside this scope.
    #[must_use]
    pub fn space_path(&self, vault_path: &str) -> String {
        let relative = if self.folder.is_empty() {
            vault_path
        } else {
            vault_path
                .strip_prefix(self.folder.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
                .unwrap_or(vault_path)
        };
        join(&self.space_folder, relative)
    }

    /// The vault path of a space path, when the scope holds that part of the
    /// space.
    #[must_use]
    pub fn vault_path(&self, space_path: &str) -> Option<String> {
        let relative = if self.space_folder.is_empty() {
            space_path
        } else {
            space_path
                .strip_prefix(self.space_folder.as_str())?
                .strip_prefix('/')?
        };
        Some(join(&self.folder, relative))
    }
}

fn join(folder: &str, relative: &str) -> String {
    if folder.is_empty() {
        relative.to_string()
    } else {
        format!("{folder}/{relative}")
    }
}

/// The SilverBullet scopes of a vault, deepest folder first, so a nested
/// scope wins over the one around it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpaceScopes {
    scopes: Vec<SpaceScope>,
}

impl SpaceScopes {
    /// The scopes `[silverbullet]` declares: each of `spaces`, then, with
    /// `routes = true`, the `local_root` of each SilverBullet route mapped
    /// onto its profile's `remote_root`. A folder listed twice keeps its
    /// first entry.
    #[must_use]
    pub fn from_config(config: &VaultConfig) -> Self {
        if !Self::configured(config) {
            return Self::default();
        }
        let mut scopes = config
            .silverbullet
            .spaces
            .iter()
            .map(|folder| SpaceScope {
                folder: trim_folder(folder),
                space_folder: String::new(),
                route: None,
            })
            .collect::<Vec<_>>();
        if config.silverbullet.routes {
            for (name, route) in &config.integrations.routes {
                if route.connector != IntegrationConnectorConfig::SilverBullet {
                    continue;
                }
                let Some(local_root) = route.local_root.as_deref() else {
                    continue;
                };
                let space_folder = config
                    .integrations
                    .silverbullet
                    .profiles
                    .get(&route.profile)
                    .and_then(|profile| profile.remote_root.as_deref())
                    .map_or_else(String::new, trim_folder);
                scopes.push(SpaceScope {
                    folder: trim_folder(&local_root.to_string_lossy()),
                    space_folder,
                    route: Some(name.clone()),
                });
            }
        }
        Self::new(scopes)
    }

    /// Whether `[silverbullet]` declares any scope, without reading the
    /// route configuration.
    #[must_use]
    pub fn configured(config: &VaultConfig) -> bool {
        !config.silverbullet.spaces.is_empty() || config.silverbullet.routes
    }

    /// The Markdown dialect of the note at `vault_path`.
    #[must_use]
    pub fn dialect_of(&self, vault_path: &str) -> crate::parser::MarkdownDialect {
        if self.scope_of(vault_path).is_some() {
            crate::parser::MarkdownDialect::SilverBullet
        } else {
            crate::parser::MarkdownDialect::Obsidian
        }
    }

    #[must_use]
    pub fn new(scopes: Vec<SpaceScope>) -> Self {
        let mut unique: Vec<SpaceScope> = Vec::new();
        for scope in scopes {
            if !unique.iter().any(|seen| seen.folder == scope.folder) {
                unique.push(scope);
            }
        }
        unique.sort_by(|left, right| {
            right
                .folder
                .len()
                .cmp(&left.folder.len())
                .then_with(|| left.folder.cmp(&right.folder))
        });
        Self { scopes: unique }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scopes.is_empty()
    }

    #[must_use]
    pub fn scopes(&self) -> &[SpaceScope] {
        &self.scopes
    }

    /// The innermost scope holding the vault path.
    #[must_use]
    pub fn scope_of(&self, vault_path: &str) -> Option<&SpaceScope> {
        self.scopes.iter().find(|scope| scope.contains(vault_path))
    }

    /// A stable description of the scopes, which changes whenever a vault
    /// path's scope or space path could.
    #[must_use]
    pub fn fingerprint(&self) -> String {
        self.scopes
            .iter()
            .map(|scope| format!("{}\u{1f}{}", scope.folder, scope.space_folder))
            .collect::<Vec<_>>()
            .join("\u{1e}")
    }
}

fn trim_folder(folder: &str) -> String {
    let folder = folder.replace('\\', "/");
    let trimmed = folder.trim_matches('/');
    if trimmed == "." {
        String::new()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        IntegrationRouteConfig, SilverBulletConfig, SilverBulletProfileConfig, VaultConfig,
    };

    fn scope(folder: &str, space_folder: &str) -> SpaceScope {
        SpaceScope {
            folder: folder.to_string(),
            space_folder: space_folder.to_string(),
            route: None,
        }
    }

    #[test]
    fn maps_vault_paths_onto_space_paths() {
        let whole = scope("", "");
        assert!(whole.contains("a/b.md"));
        assert_eq!(whole.space_path("a/b.md"), "a/b.md");
        assert_eq!(whole.vault_path("a/b.md").as_deref(), Some("a/b.md"));

        let garden = scope("Imported/Garden", "Garden");
        assert!(garden.contains("Imported/Garden/x/y.md"));
        assert!(!garden.contains("Imported/Gardening.md"));
        assert!(!garden.contains("Imported/Garden"));
        assert_eq!(garden.space_path("Imported/Garden/x/y.md"), "Garden/x/y.md");
        assert_eq!(
            garden.vault_path("Garden/x/y.md").as_deref(),
            Some("Imported/Garden/x/y.md")
        );
        assert_eq!(garden.vault_path("Other/y.md"), None);
        assert_eq!(garden.vault_path("Gardening/y.md"), None);
    }

    #[test]
    fn nested_scopes_win_and_duplicates_keep_the_first() {
        let scopes = SpaceScopes::new(vec![
            scope("", ""),
            scope("Spaces/Inner", ""),
            scope("Spaces/Inner", "Other"),
        ]);
        assert_eq!(scopes.scopes().len(), 2);
        assert_eq!(
            scopes
                .scope_of("Spaces/Inner/a.md")
                .map(|scope| scope.folder.as_str()),
            Some("Spaces/Inner")
        );
        assert_eq!(
            scopes
                .scope_of("Spaces/Inner/a.md")
                .map(|scope| scope.space_folder.as_str()),
            Some("")
        );
        assert_eq!(
            scopes
                .scope_of("Notes/a.md")
                .map(|scope| scope.folder.as_str()),
            Some("")
        );
    }

    #[test]
    fn defaults_declare_no_scopes() {
        let scopes = SpaceScopes::from_config(&VaultConfig::default());
        assert!(scopes.is_empty());
        assert_eq!(scopes.scope_of("a.md"), None);
        assert_eq!(scopes.fingerprint(), "");
    }

    #[test]
    fn reads_spaces_and_route_roots_from_config() {
        let mut config = VaultConfig {
            silverbullet: SilverBulletConfig {
                spaces: vec!["/Spaces/Notes/".to_string(), ".".to_string()],
                routes: false,
            },
            ..VaultConfig::default()
        };
        config.integrations.routes.insert(
            "garden".to_string(),
            IntegrationRouteConfig {
                connector: IntegrationConnectorConfig::SilverBullet,
                profile: "garden".to_string(),
                local_root: Some("Imported/Garden".into()),
                ..IntegrationRouteConfig::default()
            },
        );
        config.integrations.routes.insert(
            "wiki".to_string(),
            IntegrationRouteConfig {
                connector: IntegrationConnectorConfig::Outline,
                profile: "wiki".to_string(),
                local_root: Some("Wiki".into()),
                ..IntegrationRouteConfig::default()
            },
        );
        config.integrations.silverbullet.profiles.insert(
            "garden".to_string(),
            SilverBulletProfileConfig {
                remote_root: Some("Garden/".to_string()),
                ..SilverBulletProfileConfig::default()
            },
        );
        let folders = |config: &VaultConfig| {
            SpaceScopes::from_config(config)
                .scopes()
                .iter()
                .map(|scope| (scope.folder.clone(), scope.space_folder.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            folders(&config),
            [
                ("Spaces/Notes".to_string(), String::new()),
                (String::new(), String::new())
            ]
        );
        config.silverbullet.routes = true;
        let scopes = SpaceScopes::from_config(&config);
        let garden = scopes
            .scope_of("Imported/Garden/Page.md")
            .expect("route scope");
        assert_eq!(garden.space_folder, "Garden");
        assert_eq!(garden.route.as_deref(), Some("garden"));
        assert_eq!(
            scopes
                .scope_of("Wiki/Page.md")
                .map(|scope| scope.folder.as_str()),
            Some("")
        );
    }
}
