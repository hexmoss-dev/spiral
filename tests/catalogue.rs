//! Every message the sources ask for is in the English catalogue, with the
//! variables the call gives, every message there is asked for, and each
//! translation has only messages the English has, with its variables.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

/// A message asked for: where, its id, and the variables given.
struct Asked {
    at: String,
    id: String,
    given: BTreeSet<String>,
}

#[test]
fn the_catalogue_has_every_message_asked_for_and_no_other() {
    let messages = messages(&Path::new(ROOT).join("locale/en-US/spiral.ftl"));
    let mut problems = Vec::new();
    let mut used = BTreeSet::new();
    for path in rust_files(&Path::new(ROOT).join("src"))
        .into_iter()
        .chain(rust_files(&Path::new(ROOT).join("crates")))
    {
        let text = fs::read_to_string(&path).expect("a source");
        for asked in asked_in(&path, &text) {
            used.insert(asked.id.clone());
            match messages.get(&asked.id) {
                None => problems.push(format!("{}: no message {}", asked.at, asked.id)),
                Some(variables) if *variables != asked.given => problems.push(format!(
                    "{}: {} takes {variables:?}, given {:?}",
                    asked.at, asked.id, asked.given
                )),
                Some(_) => {}
            }
        }
    }
    for id in messages.keys() {
        if !used.contains(id) {
            problems.push(format!("{id} is asked for nowhere"));
        }
    }
    assert_eq!(problems, Vec::<String>::new(), "{}", problems.join("\n"));
}

#[test]
fn translations_match_every_english_message_and_its_variables() {
    let english = messages(&Path::new(ROOT).join("locale/en-US/spiral.ftl"));
    let mut problems = Vec::new();
    for entry in fs::read_dir(Path::new(ROOT).join("locale")).expect("the catalogues") {
        let path = entry.expect("a language").path().join("spiral.ftl");
        let translated = messages(&path);
        for (id, variables) in &translated {
            match english.get(id) {
                None => problems.push(format!("{}: {id} is not in the English", path.display())),
                Some(known) if !variables.is_subset(known) => problems.push(format!(
                    "{}: {id} uses {variables:?}, the English {known:?}",
                    path.display()
                )),
                Some(_) => {}
            }
        }
        for (id, known) in &english {
            match translated.get(id) {
                None => problems.push(format!("{}: missing {id}", path.display())),
                Some(variables) if variables != known => problems.push(format!(
                    "{}: {id} uses {variables:?}, expected {known:?}",
                    path.display()
                )),
                Some(_) => {}
            }
        }
    }
    assert_eq!(problems, Vec::<String>::new(), "{}", problems.join("\n"));
}

fn rust_files(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).expect("a folder").flatten() {
            let path = entry.path();
            if path.is_dir() && entry.file_name() != "target" {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found
}

/// Each message of a catalogue, by id, with the variables it uses.
fn messages(path: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let text = fs::read_to_string(path).expect("the catalogue");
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
                "{id} is in {} twice",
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

/// The literal ids asked for with `tr!` in `text`, with the names of the
/// variables each call gives.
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

/// The `name = value` names after an id, up to the call's closing
/// parenthesis.
fn variables_given(after: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut depth = 0;
    let mut item = String::new();
    let mut in_string = false;
    let mut escaped = false;
    for c in after.chars() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => {
                names.extend(name_of(&item));
                return names;
            }
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                names.extend(name_of(&item));
                item.clear();
                continue;
            }
            _ => {}
        }
        if depth == 0 {
            item.push(c);
        }
    }
    names
}

fn name_of(item: &str) -> Option<String> {
    let (name, _) = item.split_once('=')?;
    let name = name.trim();
    (!name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
        .then(|| name.to_owned())
}
