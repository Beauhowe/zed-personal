use super::super::metrics::Metric;
use super::*;

fn sample(text: &str) -> Reading {
    Reading {
        id: "task".into(),
        title: "train.py".into(),
        source: "AI 工具".into(),
        started: 123,
        state: "运行中",
        active: true,
        directory: None,
        event: false,
        text: text.into(),
    }
}

fn request(readings: Vec<Reading>) -> Request {
    Request {
        readings,
        open: true,
        refresh: true,
    }
}

#[test]
fn private_snapshots_follow_logs_and_are_scoped_to_the_project() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().join("data");
    let roots = [temp.path().join("project")];
    let mut archive = Archive::default();
    let log = "step=10 reward=0.25 loss=3.5\napi_key=unrelated";
    archive.update(
        &base,
        &roots,
        Request {
            open: false,
            refresh: false,
            readings: vec![sample(log)],
        },
    )?;
    let catalog = archive
        .update(&base, &roots, request(vec![sample(log)]))?
        .context("catalog")?;
    let item = catalog.items.first().context("record")?;
    assert!(item.live);
    let path = folder(&base, &roots)?.join(format!("{}.json", item.id));
    assert!(!fs::read_to_string(&path)?.contains("unrelated"));
    assert_eq!(path.metadata()?.mode() & 0o077, 0);
    assert_eq!(
        path.parent().context("folder")?.metadata()?.mode() & 0o077,
        0
    );
    let mut resumed = Archive::default();
    let catalog = resumed
        .update(&base, &roots, request(vec![sample("step=20 reward=0.50")]))?
        .context("catalog")?;
    assert_eq!(catalog.items.len(), 1);
    let run = catalog.items.first().context("matching run")?;
    assert_eq!(run.series.points(Metric::Reward), &[(10, 0.25), (20, 0.5)]);
    assert_eq!(run.series.points(Metric::Loss), &[(10, 3.5)]);
    let quiet = resumed
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    assert!(!quiet.items.first().context("stopped")?.live);
    let other = resumed
        .update(&base, &[temp.path().join("elsewhere")], request(vec![]))?
        .context("catalog")?;
    assert!(other.items.is_empty());
    let old = resumed
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    assert_eq!(old.items.first().context("history")?.state, "上次运行");
    Ok(())
}

#[test]
fn event_files_overlay_the_same_run_without_overwriting_text_metrics() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().join("data");
    let root = temp.path().canonicalize()?.join("project");
    let dir = root.join("logs/rsl_rl/task/first");
    fs::create_dir_all(dir.join("checkpoints"))?;
    fs::write(dir.join("checkpoints/model_1.pt"), "placeholder")?;
    let event = dir.join("events.out.tfevents.test");
    let mut archive = Archive::default();
    let roots = [root.clone()];
    let mut before = sample("step=0 reward=0.1");
    before.directory = Some(root.clone());
    archive.update(&base, &roots, request(vec![before]))?;
    fs::write(
        &event,
        b"\x11\0\0\0\0\0\0\0\x9dm\xb5.\x10\x01*\r\n\x0b\n\x04loss\x15\0\0\0?Q\x18)\xfc",
    )?;
    let mut reading = sample("step=1 reward=0.2");
    reading.directory = Some(dir.clone());
    reading.event = true;
    let catalog = archive
        .update(&base, &roots, request(vec![reading]))?
        .context("catalog")?;
    assert_eq!(catalog.items.len(), 1);
    let item = catalog.items.first().context("combined")?;
    assert_eq!(item.series.points(Metric::Reward), &[(0, 0.1), (1, 0.2)]);
    assert_eq!(item.series.points(Metric::Loss), &[(1, 0.5)]);
    assert_eq!(item.weights.len(), 1);
    fs::remove_file(&event)?;
    let fresh = Archive::default()
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    assert_eq!(fresh.items.len(), 2);
    let item = fresh
        .items
        .iter()
        .find(|item| !item.series.is_empty())
        .context("original text")?;
    assert_eq!(item.series.points(Metric::Reward), &[(0, 0.1), (1, 0.2)]);
    assert!(item.series.points(Metric::Loss).is_empty());
    Ok(())
}

#[test]
fn corrupt_marker_and_bad_history_do_not_block_other_runs() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().join("data");
    let root = temp.path().canonicalize()?.join("project");
    let dir = root.join("runs/checkpoints");
    fs::create_dir_all(&dir)?;
    let path = dir.join("model_12.pt");
    fs::write(&path, "fixture")?;
    let roots = [root];
    let mut archive = Archive::default();
    let catalog = archive
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    let item = catalog.items.first().context("weight")?;
    let weight = item.weights.first().context("entry")?.clone();
    mark(&base, &roots, &item.id, &Some(weight.clone()))?;
    let mut reopened = Archive::default();
    let loaded = reopened
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    assert_eq!(
        loaded.items.first().context("run")?.best.as_ref(),
        Some(&weight)
    );
    let folder = folder(&base, &roots)?;
    fs::write(folder.join(format!("{}.best", item.id)), "bad json")?;
    save(&folder.join(format!("{}.json", digest("other"))), &false)?;
    let recovered = reopened
        .update(&base, &roots, request(vec![sample("step=0 reward=10")]))?
        .context("catalog")?;
    assert_eq!(recovered.items.len(), 2);
    assert!(recovered.notice.is_some());
    assert!(recovered.items.iter().all(|record| record.best.is_none()));
    fs::remove_file(path)?;
    assert!(mark(&base, &roots, &item.id, &Some(weight)).is_err());
    let fresh = reopened
        .update(&base, &roots, request(vec![]))?
        .context("catalog")?;
    assert_eq!(fresh.items.len(), 1);
    Ok(())
}
