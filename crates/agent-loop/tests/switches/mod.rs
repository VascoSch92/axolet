//! Recovery from durable prefixes around an actual promotion and rollback.
//! Copying a prefix simulates a crash at a point the API cannot pause at.
use super::*;
use versions::{Ledger, Rules, Versions};

fn git(dir: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?} {out:?}");
}

const MANIFEST: &str = r#"
[plugins]
messages = "context-basic"
tools = ["tool-fs"]
policies = ["policy-base"]
models = ["model-http"]
[model]
adapter = "model-http"
name = "scripted"
max_tokens = 256
context_tokens = 32000
[budget]
model_calls = 10
"#;

fn promote(source: &Path) {
    let versions = Versions::open(source).unwrap();
    let base = versions.head().unwrap();
    let ledger = Ledger::open(&source.with_file_name("ledger"));
    let dir = source.with_file_name("candidates");
    let cand = versions.new_candidate(Some(&dir), &ledger).unwrap();
    let dir = cand.dir.unwrap();
    fs::write(dir.join("axolet.toml"), format!("{MANIFEST}# approved\n")).unwrap();
    git(&dir, &["commit", "-qam", "revision"]);
    let store = source.with_file_name("gate");
    let host = Host::new(
        Arc::new(JsonlStore::new(&store)),
        Arc::new(LocalBlobStore::new(&store)),
        Limits {
            fuel: 1_000_000_000,
            time_ms: 5_000,
            memory_bytes: 64 << 20,
        },
    )
    .unwrap();
    let rules = Rules {
        main: &base,
        upstream: &["context-basic", "tool-fs", "policy-base", "model-http"],
        params: kernel::Lists::default(),
        validators: &[],
        trainers: &[],
    };
    let passed = versions
        .gate(&cand.id, &ledger, &host, &store, &[], rules)
        .unwrap();
    versions.promote(passed, None, &ledger).unwrap();
    assert_ne!(base, versions.head().unwrap());
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn promotion_and_rollback_reject_answers_from_the_old_turn() {
    for rollback in [false, true] {
        let d = dirs();
        let source = d.work.with_file_name("source");
        fs::create_dir_all(source.join("plugins")).unwrap();
        git(&source, &["init", "-q", "-b", "main"]);
        for name in ["context-basic", "tool-fs", "policy-base", "model-http"] {
            fs::write(
                source.join(format!("plugins/{name}.wasm")),
                wasm(&name.replace('-', "_")),
            )
            .unwrap();
        }
        fs::write(source.join("axolet.toml"), MANIFEST).unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-qm", "initial"]);
        let versions = Versions::open(&source).unwrap();
        let zero = versions.head().unwrap();
        if rollback {
            promote(&source);
        }
        let original = versions.head().unwrap();
        let setup = || Setup {
            source: Some(source.clone()),
            file_tools: Some(d.work.clone()),
            ..Setup::default()
        };
        let crashed = interrupted(&d, setup());
        let log = snapshot(&crashed);
        let old = id("1.1.1");
        let at = |state| position(&log, |e| is_state(e, &old, state));
        let asking = log[at(CallState::Asking)].seq;
        let granted = at(CallState::Granted);
        // After accepting the answer the loop records Running before it
        // persists Granted. The crash seam keeps just that prefix.
        assert!(matches!(
            log[granted - 1].body,
            Body::ConversationState(ConversationState::Running { .. })
        ));
        if rollback {
            versions.rollback(&zero.0).unwrap();
        } else {
            promote(&source);
        }
        let current = versions.selection().unwrap();
        assert_ne!(original, current.selected);

        let target = d.work.join("a.txt");
        for (phase, len) in [
            ("closed", log.len()),
            ("asking", at(CallState::Asking) + 1),
            ("answered", granted),
            ("granted", granted + 1),
            ("enforcing", at(CallState::Enforcing) + 1),
        ] {
            let root = d.root.with_file_name(phase);
            prefix(&crashed, &root, &log[..len]);
            if target.exists() && phase != "closed" {
                fs::remove_file(&target).unwrap();
            }
            let call = (
                "fs",
                json!({"op":"write_file","path": target,"content":"fresh"}),
            );
            let server = serve(
                vec![reply("", &[call]), reply("done", &[])],
                Box::new(|_, _| {}),
            );
            let (mut next, store, _) = agent(&root, server.port, setup());
            assert!(!next.recover(&conv()).unwrap());
            let closed = events(&*store);
            assert_eq!(ended(&closed), [EndReason::Failed]);
            if phase == "closed" {
                assert_eq!(final_states(&closed)[&old], CallState::Done);
                assert_eq!(fs::read(&target).unwrap(), b"x");
                fs::remove_file(&target).unwrap();
            } else {
                assert_eq!(final_states(&closed)[&old], CallState::Cancelled);
            }
            assert!(!next.recover(&conv()).unwrap());
            assert_eq!(events(&*store), closed);
            let inbox = Inbox::default();
            inbox.send(InboxItem::Answer(old.clone(), asking, UserAnswer::Allow));
            assert_eq!(next.turn(&conv(), &inbox).unwrap(), None);
            assert!(!target.exists());
            let start = store.head(&conv()).unwrap() + 1;
            let new = id(&format!("{start}.1.1"));
            inbox.send(InboxItem::Answer(new.clone(), asking, UserAnswer::Deny));
            inbox.send(InboxItem::Message("Write the same file.".into()));
            let responder = answers::respond(&root, &inbox, [(new.clone(), UserAnswer::Allow)]);
            assert_eq!(
                next.turn(&conv(), &inbox).unwrap(),
                Some(EndReason::Completed)
            );
            responder.join().unwrap();
            assert_eq!(server.bodies.join().unwrap().len(), 2);
            assert_eq!(fs::read(&target).unwrap(), b"fresh");
            let after = events(&*store);
            assert_eq!(final_states(&after)[&new], CallState::Done);
            assert!(after.iter().any(|e| matches!(&e.body, Body::TurnPinned(p)
                if p.commit == current.selected && p.policy_source.as_ref().unwrap_or(&p.commit) == &current.policy)));
            verifies(&store);
        }
    }
}

#[test]
#[ignore = "needs the components from plugins/build.sh"]
fn recovery_refuses_to_resume_file_only_work_on_an_unrestricted_gateway() {
    let d = dirs();
    let crash = interrupted(
        &d,
        Setup {
            file_tools: Some(d.work.clone()),
            ..Setup::default()
        },
    );
    let (mut changed, store, _) = agent(&crash, 0, Setup::default());
    assert!(!changed.recover(&conv()).unwrap());
    assert_eq!(ended(&events(&*store)), [EndReason::Failed]);
    assert_eq!(fs::read(d.work.join("a.txt")).unwrap(), b"x");
    verifies(&store);
}
