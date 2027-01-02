use std::path::PathBuf;

use anyhow::{Context as _, Result};
use db::{
    query,
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use gpui::{App, AppContext as _, Context, Entity, Task, WeakEntity, Window};
use project::Project;
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;
use workspace::{
    ItemId, Workspace, WorkspaceDb, WorkspaceId, delete_unloaded_items,
    item::{ItemEvent, SerializableItem},
};

use super::{Browser, Command};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Location {
    #[default]
    Start,
    Web {
        url: String,
    },
    Library,
    Pdf {
        path: PathBuf,
        reader: bool,
        page: Option<u32>,
    },
}

impl Location {
    pub(super) fn validated(self) -> Self {
        match self {
            Self::Web { url } => restorable_url(&url)
                .map(|url| Self::Web { url })
                .unwrap_or_default(),
            Self::Pdf { path, reader, page } => {
                if !path.is_absolute()
                    || !path
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
                    || path.as_os_str().len() > 4096
                    || path.as_os_str().as_encoded_bytes().contains(&0)
                {
                    return Self::Start;
                }
                Self::Pdf {
                    path,
                    reader,
                    page: page.filter(|page| reader && *page > 0),
                }
            }
            other => other,
        }
    }

    pub(super) fn label(&self) -> String {
        match self {
            Self::Start => "新标签页".into(),
            Self::Library => "论文库".into(),
            Self::Web { url } => Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_else(|| "网页".into()),
            Self::Pdf { path, .. } => path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        }
    }
}

fn restorable_url(raw: &str) -> Option<String> {
    if raw.len() > 8192
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    // A saved tab can trigger a GET on launch. Do not replay account actions,
    // bearer links, search terms or signed query strings from a previous session.
    let sensitive = |part: &str| {
        matches!(
            part.to_ascii_lowercase().as_str(),
            "auth"
                | "oauth"
                | "oauth2"
                | "authorize"
                | "callback"
                | "login"
                | "logout"
                | "signout"
                | "token"
                | "session"
                | "password"
                | "reset"
                | "secret"
                | "signature"
                | "unsubscribe"
                | "magic"
                | "sso"
        )
    };
    if url.query_pairs().any(|(name, _)| {
        name.split(['-', '_', '.']).any(sensitive)
            || matches!(
                name.to_ascii_lowercase().as_str(),
                "code" | "key" | "api_key"
            )
    }) {
        return None;
    }
    for segment in url.path_segments()? {
        if segment.contains(['=', ';', '@']) {
            return None;
        }
        if let Some((decoded, _)) = url::form_urlencoded::parse(segment.as_bytes()).next()
            && (decoded.split(['-', '_', '.', '/']).any(sensitive)
                || decoded.contains(['=', ';', '@', '%'])
                || (decoded.len() >= 32
                    && decoded
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')))
        {
            return None;
        }
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url.into())
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Session {
    pub key: Uuid,
    pub location: Location,
}

impl Session {
    pub(super) fn new(location: Location) -> Self {
        Self {
            key: Uuid::new_v4(),
            location: location.validated(),
        }
    }
}

pub struct BrowserTabDb(ThreadSafeConnection);

impl Domain for BrowserTabDb {
    const NAME: &'static str = stringify!(BrowserTabDb);
    const MIGRATIONS: &'static [&'static str] = &[sql!(
        CREATE TABLE personal_browser_tabs (
            workspace_id INTEGER NOT NULL,
            item_id INTEGER NOT NULL,
            state TEXT NOT NULL,
            PRIMARY KEY (workspace_id, item_id),
            FOREIGN KEY (workspace_id) REFERENCES workspaces(workspace_id)
            ON DELETE CASCADE
        ) STRICT;
    )];
}

db::static_connection!(BrowserTabDb, [WorkspaceDb]);

impl BrowserTabDb {
    query! {
        pub async fn save_tab(item_id: ItemId, workspace_id: WorkspaceId, state: String) -> Result<()> {
            INSERT OR REPLACE INTO personal_browser_tabs(item_id, workspace_id, state)
            VALUES (?, ?, ?)
        }
    }
    query! {
        pub fn get_tab(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<String>> {
            SELECT state FROM personal_browser_tabs WHERE item_id = ? AND workspace_id = ?
        }
    }
}

impl SerializableItem for Browser {
    fn serialized_item_kind() -> &'static str {
        "PersonalBrowserTab"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = BrowserTabDb::global(cx);
        delete_unloaded_items(alive_items, workspace_id, "personal_browser_tabs", &db, cx)
    }

    fn deserialize(
        _: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = BrowserTabDb::global(cx);
        window.spawn(cx, async move |cx| {
            let data = db
                .get_tab(item_id, workspace_id)?
                .context("Browser tab not saved")?;
            let mut session: Session = serde_json::from_str(&data)?;
            session.location = session.location.validated();
            cx.update(|window, cx| {
                let workspace = workspace.upgrade().context("Workspace closed")?;
                let modals = workspace.read(cx).modal_layer().clone();
                let initial = Command::Restore {
                    location: session.location.clone(),
                };
                Ok(cx.new(|cx| Browser::new(&modals, Some(initial), session, window, cx)))
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let db = BrowserTabDb::global(cx);
        let session = self.session.clone();
        Some(cx.background_spawn(async move {
            db.save_tab(item_id, workspace_id, serde_json::to_string(&session)?)
                .await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, ItemEvent::UpdateTab)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_links_and_non_web_schemes_are_not_replayed() {
        for raw in [
            "https://user:pass@example.com/",
            "https://example.com/?access_token=secret",
            "https://example.com/?%63ode=secret",
            "https://example.com/%6C%6Fgout",
            "https://example.com/reset-password/secret",
            "https://example.com/123456789012345678901234567890123",
            "https://example.com/auth/callback",
            "file:///tmp/x.pdf",
            "data:text/plain,x",
            "javascript:alert(1)",
        ] {
            assert!(restorable_url(raw).is_none(), "{raw}");
        }
        assert_eq!(
            restorable_url("https://example.net/docs/test?q=private#private").as_deref(),
            Some("https://example.net/docs/test")
        );
        assert_eq!(
            restorable_url("http://127.0.0.1:8123/news").as_deref(),
            Some("http://127.0.0.1:8123/news")
        );
    }

    #[test]
    fn only_tab_identity_and_validated_location_survive() -> Result<()> {
        for location in [
            Location::Start,
            Location::Library,
            Location::Web {
                url: "https://docs.example.org/".into(),
            },
            Location::Pdf {
                path: PathBuf::from("/tmp/研究 #1.PDF"),
                reader: true,
                page: Some(7),
            },
        ] {
            let tab = Session::new(location.clone());
            let restored: Session = serde_json::from_str(&serde_json::to_string(&tab)?)?;
            assert_eq!(restored.key, tab.key);
            assert_eq!(restored.location.validated(), location);
        }
        for path in ["data.pdf", "/tmp/not-a-pdf.html"] {
            assert_eq!(
                Location::Pdf {
                    path: path.into(),
                    reader: true,
                    page: Some(1)
                }
                .validated(),
                Location::Start
            );
        }
        Ok(())
    }
}
