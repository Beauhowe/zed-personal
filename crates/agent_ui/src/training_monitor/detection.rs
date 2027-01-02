use std::path::Path;
use util::shell::ShellKind;

pub(super) fn detect_command(command: &str) -> Option<String> {
    shell(command, 0)
}

pub(super) fn detect_argv(argv: &[String]) -> Option<String> {
    invocation(argv, 0)
}

fn shell(command: &str, depth: usize) -> Option<String> {
    if depth > 4 || command.len() > 64 * 1024 {
        return None;
    }
    // Splitting on whitespace or stripping quotes before separating commands
    // would turn a quoted example or a directory containing '&' into a launch.
    let mut chars = command.char_indices().peekable();
    let mut quote = None;
    let mut start = 0;
    let mut comment = false;
    let mut segments = Vec::new();
    while let Some((index, character)) = chars.next() {
        if comment {
            if character == '\n' {
                start = index + 1;
                comment = false;
            }
        } else if character == '\\' && quote != Some('\'') {
            chars.next()?;
        } else if let Some(delimiter) = quote {
            if character == delimiter {
                quote = None;
            }
        } else {
            match character {
                '\'' | '"' => quote = Some(character),
                // Do not interpret heredoc bodies, substitutions or function
                // definitions as top-level commands.
                '<' if chars.peek().is_some_and(|(_, next)| *next == '<') => return None,
                '(' | ')' | '\x60' => return None,
                '#' if start == index
                    || command.get(start..index)?.ends_with(char::is_whitespace) =>
                {
                    segments.push(command.get(start..index)?);
                    comment = true;
                }
                '&' if command.get(start..index)?.ends_with(['>', '<']) => {}
                ';' | '&' | '|' | '\n' => {
                    segments.push(command.get(start..index)?);
                    start = index + 1;
                }
                _ => {}
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if !comment {
        segments.push(command.get(start..)?);
    }
    segments.into_iter().find_map(|segment| {
        let argv = ShellKind::Posix.split(segment)?;
        invocation(&argv, depth)
    })
}

fn assignment(value: &str) -> bool {
    value.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
    })
}

fn basename(value: &str) -> Option<&str> {
    if value.starts_with('-') || value.contains('=') {
        return None;
    }
    Path::new(value).file_name()?.to_str()
}

fn training_name(name: &str, stem: &str) -> Option<String> {
    if name.len() > 96
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return None;
    }
    if name.ends_with(".sh") && stem.starts_with("train") {
        return Some(name.to_owned());
    }
    let stem = stem.to_ascii_lowercase();
    ["train", "pretrain", "finetune", "fine_tune", "run_train"]
        .iter()
        .any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.is_empty()
                    || suffix.starts_with(['_', '-'])
                    || suffix.starts_with(|c: char| c.is_ascii_digit())
            })
        })
        .then(|| name.to_owned())
}

fn script(path: &str, extension: &str) -> Option<String> {
    let name = basename(path)?;
    training_name(name, name.strip_suffix(extension)?)
}

fn module(name: &str) -> Option<String> {
    if !name.split('.').all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|character| character == '_' || character.is_alphanumeric())
    }) {
        return None;
    }
    training_name(name, name.rsplit('.').next()?)
}

fn launcher(mut args: &[String]) -> Option<String> {
    let mut is_module = false;
    while let Some((argument, rest)) = args.split_first() {
        if !argument.starts_with('-') {
            break;
        }
        args = rest;
        if argument == "--" {
            break;
        }
        if argument.contains('=') {
            continue;
        }
        // Only consume known launcher options. An arbitrary option's value
        // may look like a training script even when the actual target is not.
        let option = argument.trim_start_matches('-').replace('-', "_");
        match option.as_str() {
            "m" | "module" => is_module = true,
            "standalone" | "multi_gpu" | "cpu" | "use_deepspeed" | "use_fsdp" | "no_python"
            | "use_env" | "quiet" | "no_local_rank" | "no_ssh" | "no_ssh_check" | "debug" => {}
            "nproc_per_node" | "nnodes" | "node_rank" | "master_addr" | "master_port"
            | "rdzv_backend" | "rdzv_endpoint" | "rdzv_id" | "rdzv_conf" | "max_restarts"
            | "monitor_interval" | "log_dir" | "redirects" | "tee" | "local_ranks_filter"
            | "num_processes" | "num_machines" | "mixed_precision" | "machine_rank" | "gpu_ids"
            | "config_file" | "main_process_ip" | "main_process_port" | "num_gpus"
            | "num_nodes" | "hostfile" | "include" | "exclude" | "world_info" => {
                args = args.get(1..)?;
            }
            _ => return None,
        }
    }
    let target = args.first()?;
    if is_module {
        module(target)
    } else {
        script(target, ".py")
    }
}

fn python(mut args: &[String]) -> Option<String> {
    while let Some((argument, rest)) = args.split_first() {
        match argument.as_str() {
            "-m" => {
                let (name, options) = rest.split_first()?;
                return match name.as_str() {
                    "torch.distributed.run"
                    | "torch.distributed.launch"
                    | "accelerate.commands.launch"
                    | "deepspeed.launcher.runner"
                    | "deepspeed.launcher.launch" => launcher(options),
                    _ => module(name),
                };
            }
            "-W" | "-X" => args = rest.get(1..)?,
            "--" => return script(rest.first()?, ".py"),
            flag if flag.strip_prefix('-').is_some_and(|flags| {
                !flags.is_empty() && flags.chars().all(|c| "uOBEsSIq".contains(c))
            }) =>
            {
                args = rest
            }
            _ => {
                // Console scripts often appear in /proc as "python /venv/bin/torchrun ...".
                return match basename(argument)? {
                    "torchrun" | "deepspeed" => launcher(rest),
                    "accelerate" if rest.first()?.as_str() == "launch" => launcher(rest.get(1..)?),
                    _ => script(argument, ".py"),
                };
            }
        }
    }
    None
}

fn invocation(mut argv: &[String], depth: usize) -> Option<String> {
    if argv.iter().any(|argument| {
        matches!(
            argument.as_str(),
            "--help" | "-h" | "--version" | "--dry-run"
        )
    }) {
        return None;
    }
    while let Some((first, args)) = argv.split_first() {
        if assignment(first) {
            argv = args;
            continue;
        }
        let executable = basename(first)?;
        argv = match executable {
            "exec" | "nohup" | "time" | "command" => args,
            "timeout" if args.first()?.starts_with(|c: char| c.is_ascii_digit()) => {
                args.get(1..)?
            }
            "env" => {
                let mut args = args;
                while let Some((option, rest)) = args.split_first() {
                    args = match option.as_str() {
                        "--" | "-i" | "--ignore-environment" => rest,
                        "-u" | "--unset" | "-C" | "--chdir" => rest.get(1..)?,
                        _ => break,
                    };
                }
                args
            }
            "conda" | "uv" | "poetry" if args.first()?.as_str() == "run" => {
                let mut args = args.get(1..)?;
                while let Some((option, rest)) = args.split_first() {
                    args = match option.as_str() {
                        "--" | "--no-capture-output" | "--live-stream" | "--no-sync" => rest,
                        "-n" | "--name" | "-p" | "--prefix" | "--project" | "--python" => {
                            rest.get(1..)?
                        }
                        _ => break,
                    };
                }
                args
            }
            "sh" | "bash" | "zsh" | "dash" => {
                for (index, argument) in args.iter().enumerate() {
                    if !argument.starts_with('-') {
                        return script(argument, ".sh");
                    }
                    if argument.starts_with("--") {
                        continue;
                    }
                    if argument.contains('n') {
                        return None;
                    }
                    if argument.contains('c') {
                        return shell(args.get(index + 1)?, depth + 1);
                    }
                }
                return None;
            }
            "torchrun" | "deepspeed" | "accelerate" => return python(argv),
            "isaaclab.sh" if matches!(args.first()?.as_str(), "-p" | "--python") => {
                return python(args.get(1..)?);
            }
            name if name.strip_prefix("python").is_some_and(|version| {
                version.is_empty()
                    || version
                        .split('.')
                        .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
            }) =>
            {
                return python(args);
            }
            _ => return script(first, ".py").or_else(|| script(first, ".sh")),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_interpreter_wrappers_keep_only_the_training_target() {
        for (command, expected) in [
            ("python train.py --epochs 3", "train.py"),
            (
                "python3.12 -u scripts/rsl_rl/train.py --task private",
                "train.py",
            ),
            (
                "cd '/work/A & B'&&env -u DISPLAY CUDA_VISIBLE_DEVICES=1 /opt/bin/python -m pkg.train",
                "pkg.train",
            ),
            (
                r#"/bin/bash -lc 'source .venv/bin/activate && exec python -u "my project/train_nav.py" --token secret'"#,
                "train_nav.py",
            ),
            (
                "nohup bash scripts/train_ppo.sh >out.log 2>&1 &",
                "train_ppo.sh",
            ),
            (
                "source ./env.sh\n# old command\nuv run python -B ./train.py | tee run.log",
                "train.py",
            ),
            (
                "time conda run -n rl --no-capture-output python scripts/my\\ project/train-rl.py",
                "train-rl.py",
            ),
            (
                "./isaaclab.sh -p scripts/rsl_rl/train.py --headless",
                "train.py",
            ),
            ("timeout 3h ./train.sh", "train.sh"),
            ("bash ./tools/trainPPO.sh", "trainPPO.sh"),
        ] {
            assert_eq!(
                detect_command(command).as_deref(),
                Some(expected),
                "{command}"
            );
        }
    }

    #[test]
    fn distributed_launchers_find_the_entrypoint_after_their_own_options() {
        for (command, expected) in [
            (
                "torchrun --standalone --nproc-per-node 4 /work/train.py",
                "train.py",
            ),
            (
                "python -m torch.distributed.run --nproc_per_node=2 --module pkg.train",
                "pkg.train",
            ),
            (
                "accelerate launch --config_file 'project A/default.yaml' --multi_gpu train_lora.py",
                "train_lora.py",
            ),
            (
                "deepspeed --num_gpus 2 ./finetune.py --token secret",
                "finetune.py",
            ),
            (
                "/usr/bin/python3 /env/bin/torchrun --nnodes=1 --nproc_per_node=4 pretrain.py",
                "pretrain.py",
            ),
        ] {
            assert_eq!(
                detect_command(command).as_deref(),
                Some(expected),
                "{command}"
            );
        }
    }

    #[test]
    fn process_arguments_are_not_reparsed_as_shell_source() {
        let argv = [
            "/work/env A/bin/python",
            "/work/dir A/train.py",
            "--key",
            "private",
        ]
        .map(str::to_owned);
        assert_eq!(detect_argv(&argv).as_deref(), Some("train.py"));
        let shell = ["/bin/bash", "-lc", "cd /work && python -m model.train"].map(str::to_owned);
        assert_eq!(detect_argv(&shell).as_deref(), Some("model.train"));
        assert!(detect_argv(&["echo".into(), "text; python train.py".into()]).is_none());
        assert!(detect_argv(&["python train.py".into()]).is_none());
        assert!(detect_argv(&[]).is_none());
    }

    #[test]
    fn references_help_and_non_training_tools_are_not_launches() {
        for command in [
            "echo 'try this; python train.py'",
            "cat scripts/rsl_rl/train.py",
            "rg train.py scripts/ && grep 'train' train.log",
            "ps aux | grep 'python train.py'",
            "cat <<'EOF'\npython train.py\nEOF",
            "pwd # then run: python train.py; bash train.sh",
            "pytest tests/test_train.py",
            "python -m pytest train.py",
            "python -m pip install train",
            "pip install -e ./train.py",
            "python -c 'print(\"train.py\")'",
            "python train.py --help",
            "bash -n train.sh",
            "bash -lc 'echo \"python train.py\"'",
            "python evaluate.py --mode train --script scripts/train.py",
            "python /training/inference.py --weights train.pt",
            "python trainer_utils.py",
            "torchrun --nproc-per-node=2 eval.py train.py",
            "accelerate config train.py",
            "accelerate launch --config_file train.py main.py",
            "deepspeed --help",
            "unrelated --name /path/train.py",
            "python 'train.py --token secret'",
            "python 'train_abc\u{202e}.py'",
            "python 'train.py",
            "python -m",
            "env -u",
            "",
        ] {
            assert_eq!(detect_command(command), None, "{command}");
        }
    }
}
