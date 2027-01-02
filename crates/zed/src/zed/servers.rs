use std::process::Stdio;

use anyhow::{Context as _, Result, ensure};
use futures::AsyncWriteExt;
use gpui::{Context, Window, prelude::*};
use smol::channel::{Receiver, Sender, TrySendError};
use util::ResultExt;
use workspace::{Toast, Workspace, notifications::NotificationId};

use super::modes::OpenServers;

struct ServerWindow(Sender<()>);
impl gpui::Global for ServerWindow {}

pub(super) fn open(
    _: &mut Workspace,
    _: &OpenServers,
    _: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(active) = cx.try_global::<ServerWindow>() {
        match active.0.try_send(()) {
            Ok(()) | Err(TrySendError::Full(_)) => return,
            Err(TrySendError::Closed(_)) => {}
        }
    }

    let (show, requests) = smol::channel::bounded(1);
    cx.set_global(ServerWindow(show));
    cx.spawn(async move |workspace, cx| {
        if let Err(error) = cx.background_spawn(launch(requests)).await {
            log::error!("SSH training window: {error:#}");
            workspace.update(cx, |workspace, cx| {
                workspace.show_toast(Toast::new(NotificationId::unique::<ServerWindow>(),
                    "SSH 远程训练窗口启动失败。请检查系统 Python 3、PyGObject、GTK 3 和 X11。"), cx);
            }).log_err();
        }
    }).detach();
}

async fn launch(requests: Receiver<()>) -> Result<()> {
    let mut child = smol::process::Command::new("/usr/bin/python3")
        .args(["-I", "-B", "-c", include_str!("ssh_training.py")])
        .arg(paths::data_dir())
        .arg("--watch-parent")
        .current_dir("/")
        .env("GDK_BACKEND", "x11")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // The helper watches this pipe so that normal exits and crashes both stop sampling.
    let mut input = child.stdin.take().context("Missing server window pipe")?;
    let present = async {
        while requests.recv().await.is_ok() {
            input.write_all(b"p").await?;
        }
        Ok(())
    };
    let wait = async {
        ensure!(
            child.status().await?.success(),
            "Server window exited unexpectedly"
        );
        Ok(())
    };
    smol::future::race(wait, present).await
}
