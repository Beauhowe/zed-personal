use std::{path::PathBuf, sync::Arc, time::Duration};

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, AssistantMessageChunk, MessageContent,
};
use agent_client_protocol::v2::schema as acp;
use collections::HashMap;
use futures::{FutureExt as _, future::Shared};
use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use parking_lot::Mutex;

use super::ConversationView;
use crate::Agent;
use crate::conversation_backup::{self, Message, Role, Snapshot};

const STREAM_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn can_capture(agent: &Agent) -> bool {
    matches!(agent, Agent::Custom { id } if id.0.as_ref() == agent_servers::CODEX_ID)
        && paths::data_dir().ends_with("zed-personal")
}

impl ConversationView {
    pub(super) fn handle_backup_event(
        &mut self,
        thread: &Entity<AcpThread>,
        event: &AcpThreadEvent,
        cx: &mut Context<Self>,
    ) {
        if (self.backup_timer.is_some() && matches!(event, AcpThreadEvent::EntryUpdated(_)))
            || !can_capture(self.agent_key())
        {
            return;
        }
        let entry = match event {
            AcpThreadEvent::NewEntry => thread.read(cx).entries().last(),
            AcpThreadEvent::EntryUpdated(index) => thread.read(cx).entries().get(*index),
            AcpThreadEvent::Stopped { .. }
            | AcpThreadEvent::ActivityConfirmedIdle
            | AcpThreadEvent::Error => {
                self.flush_pending_backup(cx);
                return;
            }
            AcpThreadEvent::TitleUpdated | AcpThreadEvent::WorkingDirectoriesUpdated => None,
            _ => return,
        };
        match entry {
            Some(AgentThreadEntry::UserMessage(_)) if matches!(event, AcpThreadEvent::NewEntry) => {
                self.save_backup(cx);
                return;
            }
            Some(AgentThreadEntry::UserMessage(_) | AgentThreadEntry::AssistantMessage(_))
            | None => {}
            _ => return,
        }

        // Restarting this timer on each token would starve long, uninterrupted replies.
        if self.backup_timer.is_none() {
            self.backup_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(STREAM_INTERVAL).await;
                this.update(cx, |this, cx| this.save_backup(cx)).ok();
            }));
        }
    }

    pub(super) fn flush_pending_backup(&mut self, cx: &mut App) {
        if self.backup_timer.is_some() {
            self.save_backup(cx);
        }
    }

    pub(super) fn save_backup(&mut self, cx: &mut App) {
        self.backup_timer.take();
        if !can_capture(self.agent_key()) {
            return;
        }
        let Some(thread) = self.root_thread(cx) else {
            return;
        };
        let thread = thread.read(cx);
        let project = thread.project().read(cx);
        if !project.is_local()
            || project.is_shared()
            || thread.parent_session_id().is_some()
            || thread.connection().agent_id().0.as_ref() != agent_servers::CODEX_ID
            || thread.is_draft_thread()
        {
            return;
        }
        let Some(work_dirs) = thread.work_dirs() else {
            return;
        };
        let mut project = work_dirs.paths().to_vec();
        if project.is_empty() || project.iter().any(|path| !path.is_absolute()) {
            return;
        }
        project.dedup(); // PathList::paths is sorted.
        let messages = visible_messages(thread.entries());
        if messages.is_empty() {
            return;
        }
        let snapshot = Snapshot {
            session_id: thread.session_id().0.to_string(),
            title: self
                .title_override(cx)
                .or_else(|| thread.title())
                .unwrap_or_default()
                .to_string(),
            project,
            messages,
        };
        enqueue(snapshot, conversation_backup::root(), cx);
    }
}

fn hidden(meta: &Option<acp::Meta>) -> bool {
    let Some(meta) = meta else { return false };
    [
        "hidden",
        "is_hidden",
        "is_visually_hidden_from_conversation",
        "is_user_system_message",
    ]
    .iter()
    .any(|key| meta.get(*key).is_some_and(|value| value == true))
        || meta.get("channel").is_some_and(|value| value == "analysis")
        || meta
            .get("recipient")
            .and_then(|value| value.as_str())
            .is_some_and(|recipient| recipient != "all")
}

fn visible_text(content: &MessageContent) -> String {
    // The rendered Markdown can combine typed text with the contents of attached files.
    // Only retain the original text blocks intended for the user.
    content
        .source_blocks()
        .iter()
        .filter_map(|block| {
            let acp::ContentBlock::Text(text) = block else {
                return None;
            };
            let audience = text
                .annotations
                .as_ref()
                .and_then(|annotations| annotations.audience.as_ref());
            if hidden(&text.meta) || audience.is_some_and(|roles| !roles.contains(&acp::Role::User))
            {
                return None;
            }
            Some(text.text.as_str())
        })
        .collect()
}

pub(super) fn visible_messages(entries: &[AgentThreadEntry]) -> Vec<Message> {
    entries
        .iter()
        .filter_map(|entry| {
            let (role, text) = match entry {
                AgentThreadEntry::UserMessage(message)
                    if !message.indented && !hidden(&message.meta) =>
                {
                    (Role::User, visible_text(&message.content))
                }
                AgentThreadEntry::AssistantMessage(message)
                    if !message.indented && !message.is_subagent_output =>
                {
                    let text = message
                        .chunks
                        .iter()
                        .filter_map(|chunk| match chunk {
                            AssistantMessageChunk::Message { block, meta, .. } if !hidden(meta) => {
                                Some(visible_text(block))
                            }
                            _ => None,
                        })
                        .filter(|text| !text.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    (Role::Assistant, text)
                }
                _ => return None,
            };
            (!text.trim().is_empty()).then_some(Message { role, text })
        })
        .collect()
}

type BackupKey = (Vec<PathBuf>, String);

#[derive(Default)]
struct BackupWrites {
    pending: Arc<Mutex<HashMap<BackupKey, Snapshot>>>,
    last: Option<Shared<Task<bool>>>,
}

impl Global for BackupWrites {}

fn enqueue(snapshot: Snapshot, root: PathBuf, cx: &mut App) {
    // Keep writes alive after a view is collected. Pending snapshots for the same
    // session coalesce, and an older write cannot finish after a newer one.
    let writes = cx.default_global::<BackupWrites>();
    let key = (snapshot.project.clone(), snapshot.session_id.clone());
    let pending = writes.pending.clone();
    if pending.lock().insert(key.clone(), snapshot).is_some() {
        return;
    }
    let previous = writes.last.take();
    let task = cx
        .background_spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            let Some(snapshot) = pending.lock().remove(&key) else {
                return false;
            };
            conversation_backup::save(&root, &snapshot).is_ok()
        })
        .shared();
    cx.default_global::<BackupWrites>().last = Some(task.clone());
    cx.spawn(async move |cx| {
        let saved = task.await;
        cx.update(|cx| {
            crate::conversation_backup_status(
                (!saved).then(|| {
                    "上次自动备份失败。请检查目录权限、存储空间或原记录是否发生分叉。".to_owned()
                }),
                cx,
            );
        });
    })
    .detach();
}

pub(super) fn finish_writes(cx: &App) -> impl Future<Output = ()> + use<> {
    let last = cx
        .try_global::<BackupWrites>()
        .and_then(|writes| writes.last.clone());
    async move {
        if let Some(last) = last {
            last.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    async fn test_backup_writes_keep_latest_stream_and_distinct_projects(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("test directory");
        let root = directory.path().join("backups");
        let finished = cx.update(|cx| {
            for (folder, text) in [
                ("first", "Part"),
                ("second", "Separate"),
                ("first", "Part two"),
            ] {
                enqueue(
                    Snapshot {
                        session_id: "same-id".into(),
                        project: vec![directory.path().join(folder)],
                        title: folder.to_string(),
                        messages: vec![Message {
                            role: Role::Assistant,
                            text: text.to_string(),
                        }],
                    },
                    root.clone(),
                    cx,
                );
            }
            finish_writes(cx)
        });
        finished.await;
        let records = conversation_backup::list(&root).expect("list test backups");
        assert_eq!(records.len(), 2);
        for record in records {
            let snapshot = conversation_backup::read(&root, &record.id).expect("read test backup");
            let expected = if record.title == "first" {
                "Part two"
            } else {
                "Separate"
            };
            assert_eq!(
                snapshot
                    .messages
                    .first()
                    .map(|message| message.text.as_str()),
                Some(expected)
            );
        }
    }
}
