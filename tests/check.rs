//! What check says of workflows. checked.json is what agent-fab itself says of those in
//! tests/fixtures/check (scripts/record-checks.mjs).

use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[test]
fn says_what_agent_fab_says() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check").canonicalize().unwrap();
    let checked: Vec<Value> = serde_json::from_str(include_str!("fixtures/checked.json")).unwrap();
    let mut wrong = vec![];
    for call in &checked {
        let args: Vec<&str> = call["argv"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        let mut command = Command::new(env!("CARGO_BIN_EXE_agent-fab-rs"));
        // what the caller has set does not count
        command.args(&args).current_dir(&dir).env_remove("AGENT_FAB_AGENT").env_remove("PI_FAB_AGENT");
        for (name, value) in call["env"].as_object().into_iter().flatten() {
            command.env(name, value.as_str().unwrap());
        }
        let ran = command.output().unwrap();
        let here = |bytes: &[u8]| String::from_utf8_lossy(bytes).replace(dir.to_str().unwrap(), "<dir>");
        let got = (here(&ran.stdout), here(&ran.stderr), ran.status.code());
        let want = (
            call["out"].as_str().unwrap().into(),
            call["err"].as_str().unwrap().into(),
            call["code"].as_i64().map(|c| c as i32),
        );
        if got != want {
            wrong.push(format!("{}\n--- this program\n{got:#?}\n--- agent-fab\n{want:#?}", args.join(" ")));
        }
    }
    assert!(wrong.is_empty(), "{} of {} calls differ:\n\n{}", wrong.len(), checked.len(), wrong.join("\n\n"));
}
