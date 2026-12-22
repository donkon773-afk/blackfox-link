//! Общие с Multi-Harness примеры: `tests/fixtures/app-v1.json` (вторая сторона — `tests/test_apps.py`).

use bf_apps::launch::is_private_env;
use bf_apps::probe::{Proc, classify};
use bf_apps::{Manifest, Snapshot, load_dir, refusal};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Та же строка — в `tests/test_apps.py` Multi-Harness: меняя пример, замените его в обоих местах.
const FIXTURE_SHA: &str = "6c03321efac3998c2ca77e74d17406f7070ce4ace2595c4f35646ede23f3e766";

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/app-v1.json")).unwrap()
}

#[test]
fn fixture_is_the_shared_one() {
    // без «\r»: Git на Windows меняет концы строк
    let text = include_str!("fixtures/app-v1.json").replace('\r', "");
    let sum: String = Sha256::digest(text).iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(sum, FIXTURE_SHA);
}

fn manifest(fx: &Value, case: &Value) -> String {
    let mut m = fx["base"].as_object().unwrap().clone();
    for key in case["remove"].as_array().into_iter().flatten() {
        m.remove(key.as_str().unwrap());
    }
    for (k, v) in case["set"].as_object().into_iter().flatten() {
        m.insert(k.clone(), v.clone());
    }
    Value::Object(m).to_string()
}

#[test]
fn manifests_are_accepted_and_refused_like_in_the_hub() {
    let fx = fixture();
    for case in fx["manifests"].as_array().unwrap() {
        let got = Manifest::parse(&manifest(&fx, case));
        assert_eq!(got.as_ref().err().map(|e| e.code), case["error"].as_str(), "{}: {got:?}", case["name"]);
    }
}

#[test]
fn states_are_the_same_as_in_the_hub() {
    let fx = fixture();
    for case in fx["states"].as_array().unwrap() {
        let m = Manifest::parse(&manifest(&fx, case)).unwrap();
        let o = &case["observed"];
        let num = |v: &Value| v.as_u64().unwrap() as u32;
        let seen = Snapshot {
            session: num(&o["session"]),
            processes: o["processes"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| Proc {
                    pid: num(&p["pid"]),
                    ppid: num(&p["ppid"]),
                    name: p["name"].as_str().unwrap().into(),
                    path: p["path"].as_str().map(String::from),
                    session: num(&p["session"]),
                })
                .collect(),
            listeners: o["listeners"].as_array().unwrap().iter().map(|l| (num(&l[0]) as u16, num(&l[1]))).collect(),
        };
        let st = classify(&m, &seen, o["exe_exists"].as_bool().unwrap());
        assert_eq!(
            json!({"state": st.state, "pid": st.pid, "port": st.port, "name": st.name}),
            case["expect"],
            "{}",
            case["name"]
        );
        assert_eq!(json!(refusal(&m, &st)), case["refusal"], "{}", case["name"]);
    }
}

#[test]
fn keys_do_not_reach_the_launched_program() {
    let fx = fixture();
    for (list, private) in [("keep", false), ("drop", true)] {
        for pair in fx["env"][list].as_array().unwrap() {
            let (k, v) = (pair[0].as_str().unwrap(), pair[1].as_str().unwrap());
            assert_eq!(is_private_env(k, v), private, "{k}");
        }
    }
}

#[test]
fn one_broken_file_does_not_hide_the_others() {
    let fx = fixture();
    let dir = tempfile::tempdir().unwrap();
    let good = manifest(&fx, &json!({}));
    std::fs::write(dir.path().join("demo.json"), format!("\u{feff}{good}")).unwrap();
    std::fs::write(dir.path().join("copy.json"), &good).unwrap();
    std::fs::write(dir.path().join("broken.json"), "{").unwrap();
    std::fs::write(dir.path().join("notes.txt"), "не манифест").unwrap();
    let loaded = load_dir(dir.path());
    assert_eq!(loaded.apps.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["demo"]);
    let bad: Vec<_> = loaded.bad.iter().map(|(f, e)| (f.as_str(), e.code)).collect();
    assert_eq!(bad, [("broken.json", "format"), ("copy.json", "name")]);
    assert!(load_dir(&dir.path().join("нет такой")).apps.is_empty());
}
