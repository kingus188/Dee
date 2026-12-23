use super::*;
use std::{
    fs,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
};
use tempfile::TempDir;

const VALID: &str = "---\nname: sample\ndescription: demo\n---\nBody\n";

fn fixture() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().canonicalize().unwrap().join("home");
    fs::create_dir(&home).unwrap();
    (tmp, home)
}

fn put(dir: &Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("SKILL.md"), contents).unwrap();
}

fn run(home: &Path, op: Action) -> Value {
    serde_json::from_str(&execute(home, op).unwrap()).unwrap()
}

#[tokio::test]
async fn bridge_reads_fresh_details_and_resolves_only_current_ids() {
    let (_tmp, home) = fixture();
    let empty: Value =
        serde_json::from_str(&action(home.clone(), "skillsList", "").await.unwrap()).unwrap();
    assert_eq!(empty["roots"].as_array().unwrap().len(), 6);
    assert_eq!(empty["warnings"], json!([]));
    for (root, (label, _)) in empty["roots"].as_array().unwrap().iter().zip(DEFAULTS) {
        assert_eq!(root["label"], label);
        assert_eq!(root["exists"], false);
        assert_eq!(root["custom"], false);
        assert!(valid(root["id"].as_str().unwrap(), "root_"));
    }
    assert_eq!(home.read_dir().unwrap().count(), 0);
    let dir = home.join(".agents/skills/canonical");
    let root = home.join(".claude/skills");
    put(&dir, VALID);
    fs::create_dir_all(&root).unwrap();
    symlink(&dir, root.join("alias")).unwrap();
    let snapshot = run(&home, Action::List);
    assert_eq!(snapshot["skills"].as_array().unwrap().len(), 1);
    let entry = &snapshot["skills"][0];
    assert_eq!(entry["locations"][1]["label"], "Claude Code");
    let key = entry["id"].as_str().unwrap();
    assert_eq!(key, id("skill", &dir));
    let body = "\u{feff}# Changed\n";
    put(&dir, body);
    let detail: Value =
        serde_json::from_str(&action(home.clone(), "skillsRead", key).await.unwrap()).unwrap();
    assert_eq!(detail["content"], body);
    assert_eq!(detail["name"], "canonical");
    assert_eq!(detail["locations"], entry["locations"]);
    let path = dir.join("SKILL.md");
    assert_eq!(detail["filePath"], json!(path));
    // Resolve the exact Finder argument without launching Finder.
    assert_eq!(
        execute(&home, Action::Reveal(key.into())).unwrap(),
        path.to_str().unwrap()
    );
    fs::remove_file(&path).unwrap();
    symlink(root.join("outside"), &path).unwrap();
    assert!(execute(&home, Action::Reveal(key.into())).is_err());
    assert!(action(home.clone(), "skillsRead", key).await.is_err());
    for op in [
        "skillsRead",
        "skillsReveal",
        "skillsAdd",
        "skillsImport",
        "skillsRemove",
        "skillsList",
    ] {
        assert!(action(home.clone(), op, "../../outside").await.is_err());
    }
}

#[test]
fn metadata_is_bounded_and_never_evaluated() {
    let parse = |s: &str| metadata::parse(s, Path::new("/fallback"), s.len() > HEADER);
    for (body, name, desc) in [
        (
            "name: 'it''s-here'\ndescription: >-\n  One\n  two\n\n  Three",
            "it's-here",
            "One two\nThree",
        ),
        (
            "name: \"two\\u002dwords\"\ndescription: \"A\\nB # c\"",
            "two-words",
            "A\nB # c",
        ),
        (
            "name: literal\ndescription: | # comment\n  one\n  two",
            "literal",
            "one\ntwo\n",
        ),
        (
            "name: plain # comment\ndescription: https://example.test/#fragment # note",
            "plain",
            "https://example.test/#fragment",
        ),
    ] {
        let result = parse(&format!("\u{feff}---\r\n{body}\r\n...\r\n$(never-execute)"));
        assert_eq!(result, json!({"name":name,"description":desc}));
    }
    for bad in [
        "name:x\ndescription: ok",
        "name: x\nname: y\ndescription: ok",
        "name: foo",
        "name: foo\ndescription: [x]",
        "name: foo\ndescription: &alias",
        "name: foo\ndescription: \"bad\\q\"",
        "name: test\ndescription: a\n  b",
        "name: x\ndescription: 'unclosed",
        "name: a\ndescription: null",
    ] {
        assert!(
            parse(&format!("---\n{bad}\n---\nbody"))
                .get("issue")
                .is_some(),
            "{bad}"
        );
    }
    let long = format!("---\nname: a\ndescription: {}\n---", "x".repeat(HEADER));
    assert!(parse(&long)["issue"].as_str().unwrap().contains("16 KiB"));
    assert_eq!(parse("plain"), json!({"name":"fallback","description":""}));
}

#[test]
fn scan_limits_aliases_and_read_failures() {
    let (_tmp, home) = fixture();
    let root = home.join(".codex/skills");
    for path in [
        "a/b/c/four",
        "a/b/c/d/five",
        "stop",
        "stop/nested",
        "node_modules/x",
        ".hidden",
    ] {
        put(&root.join(path), "# Document");
    }
    symlink(&root, root.join("loop")).unwrap();
    put(&root.join("bad"), [0xff]);
    put(&root.join("large"), vec![b'x'; DETAIL + 1]);
    put(&root.join("cut"), format!("{}你", "x".repeat(HEADER - 1)));
    let snapshot = run(&home, Action::List);
    let list = snapshot["skills"].as_array().unwrap();
    assert_eq!(list.len(), 5);
    for value in list {
        let key = value["id"].as_str().unwrap();
        let broken = matches!(value["name"].as_str(), Some("bad" | "large"));
        assert_eq!(value.get("issue").is_some(), broken);
        assert_eq!(execute(&home, Action::Read(key.into())).is_err(), broken);
    }
    assert_eq!(snapshot["warnings"].as_array().unwrap().len(), 4);
}

#[test]
fn root_changes_roundtrip_without_deleting_skills() {
    let (_tmp, home) = fixture();
    let selected = home.join("custom");
    put(&selected.join("one"), VALID);
    let alias = home.join(".claude/skills");
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    symlink(&selected, &alias).unwrap();
    assert_eq!(run(&home, Action::List)["skills"], json!([]));
    let added = run(&home, Action::Add(alias));
    let key = id("root", &selected);
    assert_eq!(added["roots"][6]["id"], key);
    assert_eq!(added["skills"][0]["name"], "sample");
    assert_eq!(run(&home, Action::Add(selected.clone())), added);
    let path = home.join(STATE);
    let disk: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(disk, json!({"version":1,"roots":[selected]}));
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(run(&home, Action::List), added);
    assert!(
        execute(
            &home,
            Action::Remove(id("root", &home.join(".claude/skills")))
        )
        .is_err()
    );
    assert_eq!(run(&home, Action::Remove(key))["skills"], json!([]));
    assert_eq!(
        fs::read_to_string(selected.join("one/SKILL.md")).unwrap(),
        VALID
    );
}

#[test]
fn invalid_state_blocks_scanning_writes_and_import() {
    let (_tmp, home) = fixture();
    let selected = home.join("custom");
    put(&selected, VALID);
    let path = home.join(STATE);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for raw in [
        "{".to_owned(),
        json!({"version":2,"roots":[]}).to_string(),
        json!({"version":1,"roots":["relative"]}).to_string(),
        json!({"version":1,"roots":vec!["/fixture-only";65]}).to_string(),
        " ".repeat(65537),
    ] {
        fs::write(&path, &raw).unwrap();
        assert!(execute(&home, Action::List).is_err());
        assert!(execute(&home, Action::Add(selected.clone())).is_err());
        assert!(execute(&home, Action::Import(selected.clone())).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
    }
    fs::remove_file(&path).unwrap();
    let target = home.join("other");
    fs::write(&target, r#"{"version":1,"roots":[]}"#).unwrap();
    symlink(&target, &path).unwrap();
    assert!(execute(&home, Action::Add(selected)).is_err());
    assert_eq!(
        fs::read_to_string(target).unwrap(),
        r#"{"version":1,"roots":[]}"#
    );
    assert!(!home.join(".agents").exists());
}

#[test]
fn import_with_assets_permissions_and_exclusions_never_replaces() {
    let (_tmp, home) = fixture();
    let src = home.join("incoming");
    put(&src, VALID);
    fs::create_dir(src.join("assets")).unwrap();
    let asset = src.join("assets/run");
    fs::write(&asset, b"asset").unwrap();
    fs::set_permissions(&asset, fs::Permissions::from_mode(0o755)).unwrap();
    for file in [".git", "node_modules", ".DS_Store", ".env", ".env.local"] {
        fs::write(src.join(file), "synthetic").unwrap();
    }
    let root = home.join(".agents/skills");
    let dest = root.join("sample");
    fs::create_dir_all(&dest).unwrap();
    assert!(execute(&home, Action::Import(src.clone())).is_err());
    assert_eq!(dest.read_dir().unwrap().count(), 0);
    fs::remove_dir(&dest).unwrap();
    symlink(&src, &dest).unwrap();
    assert!(execute(&home, Action::Import(src.clone())).is_err());
    assert!(dest.is_symlink());
    fs::remove_file(&dest).unwrap();
    let result = run(&home, Action::Import(src.clone()));
    assert_eq!(result["skillId"], id("skill", &dest));
    assert_eq!(result["snapshot"]["skills"][0]["id"], result["skillId"]);
    assert_eq!(root.read_dir().unwrap().count(), 1);
    assert_eq!(dest.read_dir().unwrap().count(), 2);
    assert_eq!(fs::read(dest.join("assets/run")).unwrap(), b"asset");
    assert_ne!(
        fs::metadata(dest.join("assets/run"))
            .unwrap()
            .permissions()
            .mode()
            & 0o100,
        0
    );
    put(&src, format!("{VALID}changed"));
    assert!(execute(&home, Action::Import(src)).is_err());
    assert_eq!(fs::read_to_string(dest.join("SKILL.md")).unwrap(), VALID);
}

#[test]
fn refused_import_cleans_only_its_own_stage() {
    let (_tmp, home) = fixture();
    let src = home.join("incoming");
    let root = home.join(".agents/skills");
    put(&root.join("existing"), "existing");
    let reject = || {
        assert!(execute(&home, Action::Import(src.clone())).is_err());
        assert_eq!(root.read_dir().unwrap().count(), 1);
        assert_eq!(
            fs::read_to_string(root.join("existing/SKILL.md")).unwrap(),
            "existing"
        );
    };
    for slug in ["../unsafe", "-bad", "a--b", "com1", "aux", "A", "a_"] {
        put(&src, VALID.replace("sample", slug));
        reject();
    }
    put(&src, "plain");
    reject();
    put(&src, VALID);
    let link = src.join(".env.link");
    symlink(root.join("existing"), &link).unwrap();
    reject();
    fs::remove_file(&link).unwrap();
    let socket = UnixListener::bind(src.join("s")).unwrap();
    reject();
    drop(socket);
    fs::remove_file(src.join("s")).unwrap();
    let huge = src.join("huge");
    fs::File::create(&huge)
        .unwrap()
        .set_len(11 * DETAIL as u64)
        .unwrap();
    reject();
    fs::remove_file(huge).unwrap();
    fs::create_dir_all(src.join("a/".repeat(17))).unwrap();
    reject();
}

#[test]
fn unsafe_import_ancestor_is_never_followed_for_writes() {
    let (_tmp, home) = fixture();
    let src = home.join("incoming");
    put(&src, VALID);
    let outside = home.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, home.join(".agents")).unwrap();
    assert!(execute(&home, Action::Import(src)).is_err());
    assert_eq!(outside.read_dir().unwrap().count(), 0);
}

#[test]
fn scanning_and_import_have_separate_entry_budgets() {
    let (_tmp, home) = fixture();
    let source = home.join("wide");
    put(&source, VALID);
    // Excluded entries consume the import budget too, without copying their contents.
    for i in 0..2001 {
        fs::File::create(source.join(format!(".env.synthetic-{i}"))).unwrap();
    }
    assert!(
        execute(&home, Action::Import(source))
            .unwrap_err()
            .contains("2000")
    );
    let root = home.join(".agents/skills");
    assert_eq!(root.read_dir().unwrap().count(), 0);
    for i in 0..10001 {
        fs::File::create(root.join(i.to_string())).unwrap();
    }
    let snapshot = run(&home, Action::List);
    assert!(snapshot["warnings"][0].as_str().unwrap().contains("10000"));
}

#[test]
fn total_size_limit_rolls_back_without_touching_source() {
    let (_tmp, home) = fixture();
    let source = home.join("source");
    put(&source, VALID);
    for i in 0..6 {
        fs::File::create(source.join(i.to_string()))
            .unwrap()
            .set_len(9 * DETAIL as u64)
            .unwrap();
    }
    assert!(
        execute(&home, Action::Import(source.clone()))
            .unwrap_err()
            .contains("50 MiB")
    );
    assert_eq!(source.read_dir().unwrap().count(), 7);
    assert_eq!(home.join(".agents/skills").read_dir().unwrap().count(), 0);
}

#[test]
fn disappearing_custom_root_can_be_removed_and_default_errors_are_warnings() {
    let (_tmp, home) = fixture();
    let custom = home.join("custom");
    fs::create_dir(&custom).unwrap();
    run(&home, Action::Add(custom.clone()));
    fs::remove_dir(&custom).unwrap();
    fs::create_dir(home.join(".codex")).unwrap();
    fs::write(home.join(".codex/skills"), "not a directory").unwrap();
    let snapshot = run(&home, Action::List);
    assert_eq!(snapshot["roots"][6]["exists"], false);
    assert_eq!(snapshot["warnings"].as_array().unwrap().len(), 2);
    let updated = run(&home, Action::Remove(id("root", &custom)));
    assert_eq!(updated["roots"].as_array().unwrap().len(), 6);
    assert!(!custom.exists());
}
