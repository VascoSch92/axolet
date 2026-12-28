//! Makes the check of a task from regression tests that you chose: a
//! verifier of schema 1 (docs/17), as `grade-tests` grades it.
//!
//! The tests, the known fix and the wrong ones come from its settings, which is
//! how `axolet env make` tells them, or from the crate, in `src/chosen.rs`.
//! As axolet ships it there are none in the crate. To put them there, copy its
//! directory to a name of your own, such as `plugins/my-tests`, choose them
//! there, name that in `generators` of `train.toml`, and commit both. Leave the
//! `name` in its `Cargo.toml` as it is, which the lock file has too. `axolet
//! bump` would write over a change to this one.
//!
//! What is in the crate and in the settings is private: no search is shown it.
//! Leave the crate out of what an agent works on, if that is its own source.
//! Nor write or open it in a conversation with the agent that you train: that
//! keeps it, and can be made into a task.
//!
//! What it makes is a proposal. Whether the check can be trusted is found
//! out when axolet admits the case.

wit_bindgen::generate!({ path: "../../wit", world: "harness:api/generator" });

mod chosen;

use std::collections::BTreeMap;

use harness::api::artifact_read::get;
use harness::api::generator_settings;
use harness::api::task_types::NewFile;
use serde::Deserialize;
use serde_json::{Value, json};

/// A command that runs a test, and what it prints if the program is right.
///
/// The test has to print what the program computes, and not whether that is
/// right: the answer is for `prints` alone. What is in a file of the test,
/// the program that is graded can read. An answer that is easy to guess,
/// such as `True` or `OK`, shows nothing. It is compared to the byte, so a
/// right program that prints something else too does not pass: run the test
/// so that only the answer is on stdout.
pub struct Test {
    /// A search sees it, so it must not say what is tested for.
    pub name: &'static str,
    pub argv: &'static [&'static str],
    pub prints: &'static str,
}

/// The check of one task.
pub struct Case {
    /// The prompt of the task, to the letter. It is no digest: another seed
    /// or another axolet gives the same task another one.
    pub prompt: &'static str,
    /// What the tests need of the environment.
    pub needs: &'static [&'static str],
    /// Some that fail before the fix, and some that hold what works.
    pub tests: &'static [Test],
    /// The files of the tests, by their path in the workspace. They are put
    /// over those of a run. None is executable: run a script with `sh`.
    pub files: &'static [(&'static str, &'static [u8])],
    /// A patch with a known fix.
    pub reference: &'static [u8],
    /// Patches that don't fix it, or that break something else.
    pub wrong: &'static [&'static [u8]],
}

const REFERENCE: &str = "reference.patch";

/// The same as the settings have it: a file and a patch is a text.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Told {
    prompt: String,
    #[serde(default)]
    needs: Vec<String>,
    tests: Vec<ToldTest>,
    #[serde(default)]
    files: BTreeMap<String, String>,
    reference: String,
    #[serde(default)]
    wrong: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ToldTest {
    name: String,
    argv: Vec<String>,
    prints: String,
}

/// The settings, or `None` if there are none.
fn told(settings: &str) -> Result<Option<Told>, String> {
    let wrong = |e: serde_json::Error| format!("the settings of verify-tests: {e}");
    match serde_json::from_str(settings).map_err(wrong)? {
        Value::Object(none) if none.is_empty() => Ok(None),
        some => serde_json::from_value(some).map(Some).map_err(wrong),
    }
}

/// The check of the task with this digest. Of each test it is given the name,
/// the command and what that prints.
fn draft<'a>(
    task: &str,
    needs: Value,
    tests: &[[Value; 3]],
    files: impl Iterator<Item = (&'a str, &'a [u8])>,
    reference: &[u8],
    wrong: &[&[u8]],
) -> ArtifactDraft {
    let name = |n: usize| format!("wrong-{}.patch", n + 1);
    let fixes = wrong.iter().enumerate().map(|(n, patch)| (name(n), *patch));
    let files = files.map(|(path, data)| (path.to_string(), data));
    let files = files.chain([(REFERENCE.to_string(), reference)]);
    let each = |i: usize| tests.iter().map(|t| t[i].clone()).collect::<Value>();
    let body = json!({
        "task": task,
        "needs": needs,
        "commands": each(1),
        "prints": each(2),
        "names": each(0),
        "reference": REFERENCE,
        "wrong": (0..wrong.len()).map(name).collect::<Vec<_>>(),
    });
    ArtifactDraft {
        kind: ArtifactKind::Verifier,
        schema: 1,
        body: body.to_string(),
        files: files
            .chain(fixes)
            .map(|(path, data)| NewFile {
                path,
                data: data.into(),
                executable: false,
            })
            .collect(),
    }
}

/// That of a case in the crate.
fn chosen(task: &str, case: &Case) -> ArtifactDraft {
    let test = |t: &Test| [json!(t.name), json!(t.argv), json!(t.prints)];
    let tests: Vec<_> = case.tests.iter().map(test).collect();
    let files = case.files.iter().copied();
    draft(
        task,
        json!(case.needs),
        &tests,
        files,
        case.reference,
        case.wrong,
    )
}

/// That of the one in the settings.
fn set(task: &str, case: &Told) -> ArtifactDraft {
    let test = |t: &ToldTest| [json!(t.name), json!(t.argv), json!(t.prints)];
    let tests: Vec<_> = case.tests.iter().map(test).collect();
    let files = case
        .files
        .iter()
        .map(|(path, text)| (&**path, text.as_bytes()));
    let wrong: Vec<_> = case.wrong.iter().map(|patch| patch.as_bytes()).collect();
    let reference = case.reference.as_bytes();
    draft(task, json!(case.needs), &tests, files, reference, &wrong)
}

/// A check for each case that is of the task with this digest and body.
fn drafts(
    cases: &[Case],
    told: Option<&Told>,
    task: &str,
    body: &str,
) -> Result<Vec<ArtifactDraft>, String> {
    let body: Value = serde_json::from_str(body).map_err(|e| format!("the task: {e}"))?;
    let of = cases.iter().filter(|case| body["prompt"] == case.prompt);
    let told = told.filter(|case| body["prompt"] == *case.prompt);
    let told = told.map(|case| set(task, case));
    Ok(of.map(|case| chosen(task, case)).chain(told).collect())
}

struct VerifyTests;

impl Guest for VerifyTests {
    fn kinds() -> GeneratorKinds {
        GeneratorKinds {
            takes: vec![ArtifactKind::Task],
            makes: vec![ArtifactKind::Verifier],
        }
    }

    fn generate(inputs: Vec<ArtifactRef>, _seed: u64) -> Result<Vec<ArtifactDraft>, String> {
        let told = told(&generator_settings::get())?;
        if chosen::CASES.is_empty() && told.is_none() {
            return Err("no test is chosen: src/chosen.rs of its crate says how".into());
        }
        let mut all = Vec::new();
        for task in &inputs {
            let body = get(task).ok_or("the task is not there")?.body;
            all.extend(drafts(chosen::CASES, told.as_ref(), &task.digest, &body)?);
        }
        Ok(all)
    }
}

export!(VerifyTests);

#[cfg(test)]
mod tests {
    use super::*;

    const CASE: Case = Case {
        prompt: "fix it",
        needs: &["python-3.13"],
        tests: &[
            Test {
                name: "some",
                argv: &["python3", "t.py"],
                prints: "3\n",
            },
            Test {
                name: "none",
                argv: &["python3", "u.py"],
                prints: "0\n",
            },
        ],
        files: &[("t.py", b"test")],
        reference: b"fix",
        wrong: &[b"a", b"b"],
    };

    #[test]
    fn the_tests_and_the_fixes_are_in_one_check() {
        let made = chosen("sha256:22b1", &CASE);
        let body: Value = serde_json::from_str(&made.body).unwrap();
        let is = json!({
            "task": "sha256:22b1", "needs": ["python-3.13"],
            "commands": [["python3", "t.py"], ["python3", "u.py"]],
            "prints": ["3\n", "0\n"], "names": ["some", "none"],
            "reference": "reference.patch", "wrong": ["wrong-1.patch", "wrong-2.patch"],
        });
        assert_eq!(body, is);
        let files = made.files.iter().map(|f| (&*f.path, &f.data[..]));
        let are: [(&str, &[u8]); 4] = [
            ("t.py", b"test"),
            ("reference.patch", b"fix"),
            ("wrong-1.patch", b"a"),
            ("wrong-2.patch", b"b"),
        ];
        assert_eq!(files.collect::<Vec<_>>(), are);
    }

    #[test]
    fn a_task_gets_the_checks_that_were_chosen_for_it() {
        let other = Case {
            prompt: "fix it.",
            ..CASE
        };
        let cases = [CASE, other, CASE];
        let made = |body| drafts(&cases, None, "sha256:22b1", body).map(|all| all.len());
        assert_eq!(made(r#"{"prompt": "fix it"}"#), Ok(2));
        assert_eq!(made(r#"{"prompt": "fix it."}"#), Ok(1));
        assert_eq!(made(r#"{"prompt": "fix"}"#), Ok(0));
        assert_eq!(made(r#"{"needs": []}"#), Ok(0));
        assert!(made("no").is_err());
    }

    #[test]
    fn the_settings_give_the_same_check_as_the_crate() {
        let settings = json!({
            "prompt": "fix it", "needs": ["python-3.13"],
            "tests": [
                {"name": "some", "argv": ["python3", "t.py"], "prints": "3\n"},
                {"name": "none", "argv": ["python3", "u.py"], "prints": "0\n"},
            ],
            "files": {"t.py": "test"}, "reference": "fix", "wrong": ["a", "b"],
        });
        let case = told(&settings.to_string()).unwrap().unwrap();
        let made = |cases, told, body| drafts(cases, told, "sha256:22b1", body).unwrap();
        let body = r#"{"prompt": "fix it"}"#;
        let (set, chosen) = (made(&[], Some(&case), body), made(&[CASE], None, body));
        let files = |made: &[ArtifactDraft]| -> Vec<_> {
            let files = made[0].files.iter();
            files.map(|f| (f.path.clone(), f.data.clone())).collect()
        };
        assert_eq!(set[0].body, chosen[0].body);
        assert_eq!(files(&set), files(&chosen));
        // It is for one task.
        assert_eq!(made(&[], Some(&case), r#"{"prompt": "fix"}"#).len(), 0);

        assert!(told("{}").unwrap().is_none());
        assert!(told(r#"{"prompt": "fix it"}"#).is_err());
        assert!(told(r#"{"prompts": []}"#).is_err());
    }
}
