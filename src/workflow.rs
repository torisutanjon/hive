//! Shared workflows: v1's `src/workflow.ts` rules and texts.

use std::collections::{BTreeMap, HashSet};

use regex::{Captures, Regex, bytes};
use serde_json::Value;

use crate::config;
use crate::domain::{DomainError, context, js_trim};

#[derive(Debug, PartialEq)]
pub struct WorkflowArg {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
    pub pattern: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Workflow {
    pub name: String,
    pub description: String,
    pub arguments: Vec<WorkflowArg>,
    pub body: String,
}

#[derive(Debug, Default)]
pub struct Workflows {
    pub valid: Vec<Workflow>,
    pub invalid: Vec<(String, String)>,
}

const NAME: &str = r"^[a-z0-9][a-z0-9-]*$";
const ARG: &str = r"^[A-Za-z_][A-Za-z0-9_-]*$";
pub(crate) const FRONT: &str = r"(?s)\A---\n(.*?)\n---(?:\n|\z)(.*)\z";
const PLACEHOLDER: &str = r"\{\{[\t\n\x0B\f\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*([A-Za-z_][A-Za-z0-9_-]*)[\t\n\x0B\f\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}]*\}\}";

fn fixed(pattern: &str) -> Result<Regex, DomainError> {
    Regex::new(pattern).map_err(|_| DomainError::Internal)
}

/// v1 `new RegExp(p)`, linear-time.
fn compile(pattern: &str) -> Option<bytes::Regex> {
    bytes::RegexBuilder::new(pattern)
        .unicode(false)
        .size_limit(1 << 20)
        .build()
        .ok()
}

pub fn parse(name: &str, text: &str) -> Result<Workflow, DomainError> {
    if !fixed(NAME)?.is_match(name) {
        return Err(context(
            "workflow name must be lowercase letters, digits and dashes",
        ));
    }
    let text = text.replace("\r\n", "\n");
    let front = fixed(FRONT)?
        .captures(&text)
        .ok_or_else(|| context("missing frontmatter (--- ... ---)"))?;
    let yaml: Value = serde_saphyr::from_str_with_options(&front[1], config::yaml_options())
        .map_err(|_| context("frontmatter is not valid YAML"))?;
    let description = yaml
        .get("description")
        .and_then(Value::as_str)
        .filter(|d| !js_trim(d).is_empty())
        .ok_or_else(|| context("description is required"))?;
    let items = match yaml.get("arguments") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(items)) => items,
        Some(_) => return Err(context("arguments must be a list")),
    };
    let arg_name = fixed(ARG)?;
    let mut seen = HashSet::new();
    let mut arguments = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let arg = argument(item, &arg_name)
            .ok_or_else(|| DomainError::Context(format!("arguments[{i}] is invalid")))?;
        if !seen.insert(arg.name.clone()) {
            return Err(DomainError::Context(format!(
                "duplicate argument {}",
                arg.name
            )));
        }
        arguments.push(arg);
    }
    Ok(Workflow {
        name: name.into(),
        description: description.into(),
        arguments,
        body: front[2].into(),
    })
}

/// One `arguments` item, or `None` if v1 would refuse it.
fn argument(item: &Value, arg_name: &Regex) -> Option<WorkflowArg> {
    let object = item.as_object()?;
    let name = object.get("name")?.as_str()?;
    if !arg_name.is_match(name) {
        return None;
    }
    let description = match object.get("description") {
        None => None,
        Some(value) => Some(value.as_str()?.to_owned()),
    };
    let required = match object.get("required") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    let pattern = match object.get("pattern") {
        None => None,
        Some(value) => {
            let pattern = value.as_str()?;
            compile(pattern)?;
            Some(pattern.to_owned())
        }
    };
    Some(WorkflowArg {
        name: name.into(),
        description,
        required,
        pattern,
    })
}

pub fn render(wf: &Workflow, args: &BTreeMap<String, String>) -> Result<String, DomainError> {
    let value = |name: &str| args.get(name).map_or("", String::as_str);
    for arg in &wf.arguments {
        if arg.required && value(&arg.name).is_empty() {
            return Err(DomainError::Context(format!(
                "missing required argument: {}",
                arg.name
            )));
        }
    }
    for arg in &wf.arguments {
        let given = value(&arg.name);
        let Some(pattern) = arg.pattern.as_deref().filter(|_| !given.is_empty()) else {
            continue;
        };
        let regex = compile(pattern).ok_or(DomainError::Internal)?;
        if !regex.is_match(given.as_bytes()) {
            return Err(DomainError::Context(format!(
                "argument {} does not match {pattern}",
                arg.name
            )));
        }
    }
    let filled = fixed(PLACEHOLDER)?.replace_all(&wf.body, |found: &Captures| {
        if wf.arguments.iter().any(|arg| arg.name == found[1]) {
            value(&found[1]).to_owned()
        } else {
            found[0].to_owned()
        }
    });
    Ok(filled.into_owned())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::{parse, render};

    fn front(yaml: &str) -> String {
        format!("---\n{yaml}\n---\n")
    }

    #[test]
    fn parse_errors_match_v1() {
        const YAML: &str = "frontmatter is not valid YAML";
        const DESCRIPTION: &str = "description is required";
        const FRONTMATTER: &str = "missing frontmatter (--- ... ---)";
        let args = |list: &str| front(&format!("description: d\narguments: {list}"));
        let cases = [
            (front(""), DESCRIPTION),
            (front("# c"), DESCRIPTION),
            (front("a: ["), YAML),
            (front("- x"), DESCRIPTION),
            (front("description: 5"), DESCRIPTION),
            (args("x"), "arguments must be a list"),
            (front("arguments: x"), DESCRIPTION),
            (args("[{name: 1}]"), "arguments[0] is invalid"),
            (
                args(r#"[{name: a, required: "yes"}]"#),
                "arguments[0] is invalid",
            ),
            (
                args("[{name: a, description: ~}]"),
                "arguments[0] is invalid",
            ),
            (
                args("[{name: a},{name: a},{name: 1}]"),
                "duplicate argument a",
            ),
            (
                args(r#"[{name: a, pattern: "("}]"#),
                "arguments[0] is invalid",
            ),
            (
                args(r#"[{name: a, pattern: "(?=x)"}]"#),
                "arguments[0] is invalid",
            ),
            (front("description: d\ndescription: e"), YAML),
            ("no front matter\n".into(), FRONTMATTER),
            ("---\ndescription: d\n".into(), FRONTMATTER),
        ];
        for (text, expected) in cases {
            let error = parse("w", &text).unwrap_err();
            assert_eq!(error.to_string(), expected, "{text:?}");
        }
        assert_eq!(
            parse("Bad", &front("description: d"))
                .unwrap_err()
                .to_string(),
            "workflow name must be lowercase letters, digits and dashes"
        );
    }

    #[test]
    fn crlf_is_accepted() {
        let wf = parse("w", "---\r\ndescription: d\r\n---\r\nbody\r\n").unwrap();
        assert_eq!((wf.description.as_str(), wf.body.as_str()), ("d", "body\n"));
    }

    #[test]
    fn render_rules() {
        let text = "---\ndescription: d\narguments:\n  - name: a\n    required: true\n    \
                    pattern: '\\d'\n---\n{{ a }}|{{b}}";
        let wf = parse("w", text).unwrap();
        let render_a = |value: &str| {
            let args = BTreeMap::from([("a".to_owned(), value.to_owned())]);
            render(&wf, &args).map_err(|e| e.to_string())
        };
        assert_eq!(render_a(""), Err("missing required argument: a".into()));
        assert_eq!(render_a("x1y"), Ok("x1y|{{b}}".into()));
        assert_eq!(render_a("$1"), Ok("$1|{{b}}".into()));
        assert_eq!(
            render_a("\u{663}"),
            Err(r"argument a does not match \d".into())
        );
    }

    #[test]
    fn placeholder_whitespace_is_javascripts() {
        let text = "---\ndescription: d\narguments:\n  - name: a\n---\n\
                    {{\u{feff}a\u{a0}}}|{{\u{85}a}}";
        let wf = parse("w", text).unwrap();
        let args = BTreeMap::from([("a".to_owned(), "x".to_owned())]);
        assert_eq!(render(&wf, &args).unwrap(), "x|{{\u{85}a}}");
    }
}
