use super::super::metrics::Metric;
use super::*;
use std::{io::Write, os::unix::fs::symlink};

// Two complete TFRecords for the scalar "loss", at steps 1 and 2.
const FIRST: &[u8] =
    b"\x11\0\0\0\0\0\0\0\x9dm\xb5.\x10\x01*\r\n\x0b\n\x04loss\x15\0\0\0?Q\x18)\xfc";
const SECOND: &[u8] =
    b"\x11\0\0\0\0\0\0\0\x9dm\xb5.\x10\x02*\r\n\x0b\n\x04loss\x15\0\0\x80>\xb1\x047\x0e";

#[test]
fn nested_weights_are_grouped_with_their_run_and_sorted_numerically() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let directory = root.join("logs/study/run");
    let checkpoints = directory.join("checkpoints");
    fs::create_dir_all(&checkpoints)?;
    fs::write(directory.join("events.out.tfevents.synthetic"), FIRST)?;
    for name in [
        "model_2.pt",
        "step_10.pth",
        "model_50.ckpt",
        "policy.onnx",
        "model_21.safetensors",
        ".hidden_99.pt",
        "unrelated.pkl",
    ] {
        fs::write(checkpoints.join(name), b"metadata only")?;
    }
    let runs = Scanner::default().scan(&[root], &BTreeSet::new());
    assert_eq!(runs.len(), 1);
    let run = runs.get(&directory).expect("parent experiment");
    assert_eq!(
        run.weights.iter().map(Weight::name).collect::<Vec<_>>(),
        [
            "model_50.ckpt",
            "model_21.safetensors",
            "step_10.pth",
            "model_2.pt",
            "policy.onnx",
        ]
    );
    assert_eq!(run.series.points(Metric::Loss), &[(1, 0.5)]);
    Ok(())
}

#[test]
fn outside_paths_links_and_replaced_weights_are_not_trusted() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let base = temp.path().canonicalize()?;
    let project = base.join("study");
    let roots = [project.clone()];
    let directory = project.join("runs");
    let outside = base.join("study-other");
    fs::create_dir_all(&directory)?;
    fs::create_dir(&outside)?;
    let external = outside.join("foreign.pt");
    fs::write(&external, b"ignore")?;
    fs::write(outside.join("events.out.tfevents.foreign"), FIRST)?;
    symlink(&outside, project.join("logs"))?;
    symlink(&external, directory.join("alias.pt"))?;
    symlink(
        outside.join("events.out.tfevents.foreign"),
        directory.join("events.out.tfevents.link"),
    )?;
    fs::hard_link(&external, directory.join("hard.pt"))?;
    let original = directory.join("model.pt");
    fs::write(&original, b"one")?;
    let runs = Scanner::default().scan(&roots, &BTreeSet::from([outside]));
    let run = runs.get(&directory).expect("project run");
    assert_eq!(runs.len(), 1);
    assert!(!run.has_events);
    assert_eq!(run.weights.len(), 1);
    let weight = run.weights.first().expect("regular checkpoint");
    assert!(weight.valid(&roots));
    let replacement = directory.join("replacement");
    fs::write(&replacement, b"two")?;
    fs::rename(replacement, &original)?;
    assert!(!weight.valid(&roots));
    Ok(())
}

#[test]
fn only_known_plain_configuration_values_are_imported() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let run = temp.path().canonicalize()?;
    fs::create_dir(run.join("params"))?;
    fs::write(
        run.join("params/agent.yaml"),
        "algorithm: PPO\n  seed: 123\n  backend: !!python/object:example\napi_key: secret\n",
    )?;
    fs::write(
        run.join("params/env.yaml"),
        "robot: 'Robot_1'\n  num_envs: 1024\n  task: /private/path\n",
    )?;
    fs::write(
        run.join("experiment.json"),
        r#"{"learning_rate":0.001,"device":"cuda:0","gamma":[1,2],"token":"private"}"#,
    )?;
    let options = parameters(&run, std::slice::from_ref(&run));
    assert_eq!(
        options,
        BTreeMap::from(
            [
                ("algorithm", "PPO"),
                ("seed", "123"),
                ("robot", "Robot_1"),
                ("num_envs", "1024"),
                ("learning_rate", "0.001"),
                ("device", "cuda:0")
            ]
            .map(|(key, value)| (key.to_string(), value.to_string()))
        )
    );
    Ok(())
}

#[test]
fn appended_records_resume_and_rotated_or_removed_files_discard_stale_points() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let run = root.join("logs/trial");
    fs::create_dir_all(&run)?;
    let path = run.join("events.out.tfevents.mutable");
    let mut scanner = Scanner::default();
    let roots = [root];
    let active = BTreeSet::new();
    let (head, tail) = SECOND.split_at(18);
    fs::write(&path, [FIRST, head].concat())?;
    let initial = scanner.scan(&roots, &active);
    assert_eq!(
        initial
            .get(&run)
            .expect("initial run")
            .series
            .points(Metric::Loss),
        &[(1, 0.5)]
    );
    assert_eq!(
        scanner.events.get(&path).expect("cursor").offset,
        FIRST.len() as u64
    );
    OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(tail)?;
    for _ in 0..2 {
        let appended = scanner.scan(&roots, &active);
        assert_eq!(
            appended
                .get(&run)
                .expect("updated run")
                .series
                .points(Metric::Loss),
            &[(1, 0.5), (2, 0.25)]
        );
    }
    fs::write(&path, FIRST)?;
    let truncated = scanner.scan(&roots, &active);
    assert_eq!(
        truncated
            .get(&run)
            .expect("truncated run")
            .series
            .points(Metric::Loss),
        &[(1, 0.5)]
    );
    let replacement = run.join("replacement");
    fs::write(&replacement, SECOND)?;
    fs::rename(replacement, &path)?;
    let rotated = scanner.scan(&roots, &active);
    assert_eq!(
        rotated
            .get(&run)
            .expect("new run")
            .series
            .points(Metric::Loss),
        &[(2, 0.25)]
    );
    fs::remove_file(path)?;
    assert!(scanner.scan(&roots, &active).is_empty());
    assert!(scanner.events.is_empty());
    Ok(())
}
