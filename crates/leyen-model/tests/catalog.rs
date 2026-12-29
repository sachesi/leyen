//! Catalog integrity and plural resolution tests for Leyen's Fluent translations.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};
use meridian_i18n::{Catalog, tr};

const CRATE_DIR: &str = env!("CARGO_MANIFEST_DIR");
const ENGLISH_FTL: &str = include_str!("../../../locale/en-US/leyen.ftl");
const LOCALE_CHILD_ENV: &str = "LEYEN_CATALOG_TEST_CHILD";

struct Asked {
    at: String,
    id: String,
    given: BTreeSet<String>,
}

fn repo_root() -> PathBuf {
    Path::new(CRATE_DIR)
        .parent()
        .and_then(Path::parent)
        .expect("crate sits two levels below workspace root")
        .to_path_buf()
}

#[test]
fn english_catalog_matches_source_calls_exactly() {
    let root = repo_root();
    let english = parse_messages(&root.join("locale/en-US/leyen.ftl"));
    let mut problems = Vec::new();
    let mut used = BTreeSet::new();

    for path in rust_files(&root.join("crates")) {
        if path.ends_with("tests/catalog.rs") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("read source file");
        for asked in asked_in(&path, &text) {
            used.insert(asked.id.clone());
            match english.get(&asked.id) {
                None => problems.push(format!("{}: missing message {}", asked.at, asked.id)),
                Some(expected) if *expected != asked.given => problems.push(format!(
                    "{}: {} expects {expected:?}, given {:?}",
                    asked.at, asked.id, asked.given
                )),
                Some(_) => {}
            }
        }
    }

    for id in english.keys() {
        if !used.contains(id) {
            problems.push(format!("unused message {id}"));
        }
    }

    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn translations_have_key_and_variable_parity_with_english() {
    let locale_dir = repo_root().join("locale");
    let english = parse_messages(&locale_dir.join("en-US/leyen.ftl"));
    let mut problems = Vec::new();
    let mut checked = BTreeSet::new();

    for entry in fs::read_dir(&locale_dir).expect("read locale directory") {
        let entry = entry.expect("read locale entry");
        let lang = entry.file_name().to_string_lossy().into_owned();
        if lang == "en-US" {
            continue;
        }
        checked.insert(lang.clone());
        let translated = parse_messages(&entry.path().join("leyen.ftl"));
        compare_catalogs(&lang, &english, &translated, &mut problems);
    }

    assert_eq!(checked, BTreeSet::from(["ru".to_owned(), "uk".to_owned()]));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn english_plural_resolution() {
    if std::env::var_os(LOCALE_CHILD_ENV).is_none() {
        run_locale_child("english_plural_resolution", "C.UTF-8");
        return;
    }
    let catalog = Catalog::new("leyen", ENGLISH_FTL);
    assert_eq!(
        tr!(@ catalog, "about-summary"),
        "Run Windows games with Proton"
    );
    assert_eq!(tr!(@ catalog, "games-count", count = 1_u32), "1 game");
    assert_eq!(tr!(@ catalog, "games-count", count = 2_u32), "2 games");
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 1_u32),
        "1 process"
    );
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 5_u32),
        "5 processes"
    );
    assert_eq!(
        tr!(@ catalog, "components-installed-count", count = 1_u32),
        "1 component installed"
    );
    assert_eq!(
        tr!(@ catalog, "components-installed-count", count = 3_u32),
        "3 components installed"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-heading", title = "Valve", count = 1_u32),
        "A Game in “Valve” Is Running"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-heading", title = "Valve", count = 2_u32),
        "Games in “Valve” Are Running"
    );
}

#[test]
fn ukrainian_plural_resolution() {
    if std::env::var_os(LOCALE_CHILD_ENV).is_none() {
        run_locale_child("ukrainian_plural_resolution", "uk_UA.UTF-8");
        return;
    }
    let catalog = Catalog::new("leyen", ENGLISH_FTL);
    assert_eq!(
        tr!(@ catalog, "about-summary"),
        "Запуск ігор для Windows через Proton"
    );
    assert_eq!(tr!(@ catalog, "games-count", count = 1_u32), "1 гра");
    assert_eq!(tr!(@ catalog, "games-count", count = 2_u32), "2 гри");
    assert_eq!(tr!(@ catalog, "games-count", count = 5_u32), "5 ігор");
    assert_eq!(tr!(@ catalog, "games-count", count = 21_u32), "21 гра");
    assert_eq!(tr!(@ catalog, "processes-count", count = 1_u32), "1 процес");
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 3_u32),
        "3 процеси"
    );
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 11_u32),
        "11 процесів"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 1_u32),
        "Надано 1 теку"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 2_u32),
        "Надано 2 теки"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 5_u32),
        "Надано 5 тек"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 1_u32),
        "1 запущена"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 2_u32),
        "2 запущені"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 5_u32),
        "5 запущено"
    );
}

#[test]
fn russian_plural_resolution() {
    if std::env::var_os(LOCALE_CHILD_ENV).is_none() {
        run_locale_child("russian_plural_resolution", "ru_RU.UTF-8");
        return;
    }
    let catalog = Catalog::new("leyen", ENGLISH_FTL);
    assert_eq!(
        tr!(@ catalog, "about-summary"),
        "Запуск игр для Windows через Proton"
    );
    assert_eq!(tr!(@ catalog, "games-count", count = 1_u32), "1 игра");
    assert_eq!(tr!(@ catalog, "games-count", count = 2_u32), "2 игры");
    assert_eq!(tr!(@ catalog, "games-count", count = 5_u32), "5 игр");
    assert_eq!(tr!(@ catalog, "games-count", count = 21_u32), "21 игра");
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 1_u32),
        "1 процесс"
    );
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 4_u32),
        "4 процесса"
    );
    assert_eq!(
        tr!(@ catalog, "processes-count", count = 12_u32),
        "12 процессов"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 1_u32),
        "Доступна 1 папка"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 2_u32),
        "Доступно 2 папки"
    );
    assert_eq!(
        tr!(@ catalog, "folders-shared-count", count = 5_u32),
        "Доступно 5 папок"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 1_u32),
        "1 запущена"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 2_u32),
        "2 запущены"
    );
    assert_eq!(
        tr!(@ catalog, "group-running-badge", count = 5_u32),
        "5 запущено"
    );
}

fn run_locale_child(test_name: &str, locale: &str) {
    let exe = std::env::current_exe().expect("locate test binary");
    let root = repo_root();
    let output = Command::new(exe)
        .args(["--exact", test_name, "--nocapture"])
        .env(LOCALE_CHILD_ENV, "1")
        .env("LC_ALL", locale)
        .env("LANG", locale)
        .env_remove("LC_MESSAGES")
        .env_remove("LANGUAGE")
        .env("XDG_DATA_HOME", &root)
        .env("XDG_DATA_DIRS", &root)
        .output()
        .expect("spawn locale test child");
    assert!(
        output.status.success(),
        "{test_name} failed for {locale}:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn compare_catalogs(
    lang: &str,
    english: &BTreeMap<String, BTreeSet<String>>,
    translated: &BTreeMap<String, BTreeSet<String>>,
    problems: &mut Vec<String>,
) {
    for (id, expected_vars) in english {
        match translated.get(id) {
            None => problems.push(format!("{lang}: missing message {id}")),
            Some(vars) if vars != expected_vars => problems.push(format!(
                "{lang}: {id} uses {vars:?}, expected {expected_vars:?}"
            )),
            Some(_) => {}
        }
    }
    for id in translated.keys() {
        if !english.contains_key(id) {
            problems.push(format!("{lang}: unexpected message {id}"));
        }
    }
}

fn rust_files(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(current) = folders.pop() {
        for entry in fs::read_dir(&current).expect("read directory").flatten() {
            let path = entry.path();
            if path.is_dir() && entry.file_name() != "target" {
                folders.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }
    found
}

fn parse_messages(path: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let text = fs::read_to_string(path).expect("read catalog");
    let resource = fluent_syntax::parser::parse(text.as_str())
        .unwrap_or_else(|(_, errors)| panic!("{} does not parse: {errors:?}", path.display()));
    let mut messages = BTreeMap::new();
    for entry in resource.body {
        if let Entry::Message(message) = entry {
            let mut variables = BTreeSet::new();
            if let Some(pattern) = &message.value {
                variables_in(pattern, &mut variables);
            }
            let id = message.id.name.to_owned();
            assert!(
                messages.insert(id.clone(), variables).is_none(),
                "{id} is duplicated in {}",
                path.display()
            );
        }
    }
    messages
}

fn variables_in(pattern: &Pattern<&str>, variables: &mut BTreeSet<String>) {
    for element in &pattern.elements {
        if let PatternElement::Placeable { expression } = element {
            expression_variables(expression, variables);
        }
    }
}

fn expression_variables(expression: &Expression<&str>, variables: &mut BTreeSet<String>) {
    match expression {
        Expression::Inline(inline) => inline_variables(inline, variables),
        Expression::Select { selector, variants } => {
            inline_variables(selector, variables);
            for variant in variants {
                variables_in(&variant.value, variables);
            }
        }
    }
}

fn inline_variables(inline: &InlineExpression<&str>, variables: &mut BTreeSet<String>) {
    match inline {
        InlineExpression::VariableReference { id } => {
            variables.insert(id.name.to_owned());
        }
        InlineExpression::Placeable { expression } => expression_variables(expression, variables),
        _ => {}
    }
}

fn asked_in(path: &Path, text: &str) -> Vec<Asked> {
    let mut asked = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find("tr!(") {
        let start = from + found;
        from = start + "tr!(".len();
        let before = text[..start].chars().next_back();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':') {
            continue;
        }
        let Some(rest) = text[from..].trim_start().strip_prefix('"') else {
            continue;
        };
        let Some((id, after)) = rest.split_once('"') else {
            continue;
        };
        let line = text[..start].matches('\n').count() + 1;
        asked.push(Asked {
            at: format!("{}:{line}", path.display()),
            id: id.to_owned(),
            given: variables_given(after),
        });
    }
    asked
}

fn variables_given(after: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut depth = 0_usize;
    let mut arg = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for ch in after.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                names.extend(arg_name(&arg));
                return names;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                names.extend(arg_name(&arg));
                arg.clear();
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            arg.push(ch);
        }
    }
    names
}

fn arg_name(arg: &str) -> Option<String> {
    let (name, _) = arg.split_once('=')?;
    let name = name.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| name.to_owned())
}
