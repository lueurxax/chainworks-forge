use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::definition::{self, WorkflowFile};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimultaneousTransitionFinding {
    pub workflow_path: String,
    pub state_id: String,
    pub left_transition_index: usize,
    pub left_to: String,
    pub left_condition: String,
    pub right_transition_index: usize,
    pub right_to: String,
    pub right_condition: String,
    pub diagnostic: String,
}

pub fn scan_workflow_file_for_simultaneous_transitions(
    workflow_path: &Path,
) -> Result<Vec<SimultaneousTransitionFinding>> {
    let path_str = workflow_path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("workflow path is not valid UTF-8"))?;
    let raw = std::fs::read_to_string(workflow_path)
        .with_context(|| format!("read workflow {}", workflow_path.display()))?;
    let value: serde_yaml::Value = serde_yaml::from_str(&raw)
        .with_context(|| format!("parse workflow {}", workflow_path.display()))?;
    let is_sm = value.as_mapping().is_some_and(|m| {
        m.contains_key(serde_yaml::Value::String("initial_state".into()))
            && m.contains_key(serde_yaml::Value::String("states".into()))
    });
    if !is_sm {
        return Ok(Vec::new());
    }
    let wf = definition::load(path_str)
        .with_context(|| format!("load workflow {}", workflow_path.display()))?;
    Ok(scan_workflow_definition_for_simultaneous_transitions(
        &wf,
        &workflow_path.display().to_string(),
    ))
}

pub fn scan_workflow_definition_for_simultaneous_transitions(
    workflow: &WorkflowFile,
    workflow_path: &str,
) -> Vec<SimultaneousTransitionFinding> {
    let mut findings = Vec::new();
    let mut state_ids: Vec<_> = workflow.states.keys().cloned().collect();
    state_ids.sort();
    for state_id in state_ids {
        let Some(ts) = workflow
            .states
            .get(&state_id)
            .and_then(|s| s.transitions.as_ref())
        else {
            continue;
        };
        for li in 0..ts.len() {
            for ri in (li + 1)..ts.len() {
                let (l, r) = (&ts[li], &ts[ri]);
                if conditions_can_match_simultaneously(&l.when, &r.when) {
                    findings.push(SimultaneousTransitionFinding {
                        workflow_path: workflow_path.to_string(),
                        state_id: state_id.clone(),
                        left_transition_index: li,
                        left_to: l.to.clone(),
                        left_condition: l.when.clone(),
                        right_transition_index: ri,
                        right_to: r.to.clone(),
                        right_condition: r.when.clone(),
                        diagnostic: "transition conditions can be true at the same time".into(),
                    });
                }
            }
        }
    }
    findings
}

fn conditions_can_match_simultaneously(left: &str, right: &str) -> bool {
    let (l, r) = (parse_condition_dnf(left), parse_condition_dnf(right));
    l.iter().any(|lc| {
        r.iter().any(|rc| {
            !lc.iter()
                .any(|la| rc.iter().any(|ra| atoms_contradict(la, ra)))
        })
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Atom {
    field: String,
    op: Op,
    value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

fn parse_condition_dnf(condition: &str) -> Vec<Vec<Atom>> {
    let trimmed = condition.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        return vec![Vec::new()];
    }
    split_bool_word(trimmed, "or")
        .into_iter()
        .map(|part| {
            split_bool_word(&part, "and")
                .into_iter()
                .map(|a| parse_atom(&a))
                .collect()
        })
        .collect()
}

fn normalize_value(value: &str) -> String {
    value
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_string()
}

fn parse_atom(raw: &str) -> Atom {
    let atom = raw.trim();
    if let Some(inner) = atom
        .strip_prefix("exists(")
        .and_then(|s| s.strip_suffix(')'))
        .map(normalize_value)
        .filter(|s| !s.is_empty())
    {
        return Atom {
            field: format!("exists({inner})"),
            op: Op::Eq,
            value: "true".into(),
        };
    }
    if let Some((left, op, right)) = split_comparison(atom) {
        return Atom {
            field: left.trim().into(),
            op,
            value: normalize_value(right),
        };
    }
    Atom {
        field: format!("__unsupported__:{atom}"),
        op: Op::Eq,
        value: "true".into(),
    }
}

fn split_comparison(atom: &str) -> Option<(&str, Op, &str)> {
    [
        ("==", Op::Eq),
        ("!=", Op::Ne),
        (">=", Op::Ge),
        ("<=", Op::Le),
        (">", Op::Gt),
        ("<", Op::Lt),
    ]
    .into_iter()
    .find_map(|(n, op)| {
        find_outside_quotes(atom, n).map(|i| (&atom[..i], op, &atom[i + n.len()..]))
    })
}

fn step_quote(quote: &mut Option<char>, ch: char) -> bool {
    if matches!(ch, '\'' | '"') {
        *quote = match *quote {
            Some(cur) if cur == ch => None,
            None => Some(ch),
            other => other,
        };
        true
    } else {
        false
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.')
}

fn split_bool_word(input: &str, word: &str) -> Vec<String> {
    let (mut parts, mut start, mut quote, mut i) = (Vec::new(), 0, None, 0);
    let (bytes, wlen) = (input.as_bytes(), word.len());
    while i < bytes.len() {
        let ch = input[i..].chars().next().unwrap();
        if !step_quote(&mut quote, ch)
            && quote.is_none()
            && i + wlen <= bytes.len()
            && input[i..i + wlen].eq_ignore_ascii_case(word)
            && (i == 0 || !is_word_byte(bytes[i - 1]))
            && (i + wlen >= bytes.len() || !is_word_byte(bytes[i + wlen]))
        {
            parts.push(input[start..i].trim().to_string());
            start = i + wlen;
            i = start;
            continue;
        }
        i += ch.len_utf8();
    }
    parts.push(input[start..].trim().to_string());
    parts.retain(|p| !p.is_empty());
    parts
}

fn find_outside_quotes(input: &str, needle: &str) -> Option<usize> {
    let (mut quote, mut i) = (None, 0);
    while i < input.len() {
        let ch = input[i..].chars().next().unwrap();
        if !step_quote(&mut quote, ch) && quote.is_none() && input[i..].starts_with(needle) {
            return Some(i);
        }
        i += ch.len_utf8();
    }
    None
}

fn atoms_contradict(left: &Atom, right: &Atom) -> bool {
    if left.field != right.field {
        return match (left.field.rsplit_once('.'), right.field.rsplit_once('.')) {
            (Some((lp, ll)), Some((rp, rl))) => {
                lp == rp
                    && matches!((ll, rl), ("granted", "rejected") | ("rejected", "granted"))
                    && left.op == Op::Eq
                    && right.op == Op::Eq
                    && left.value == "true"
                    && right.value == "true"
            }
            _ => false,
        };
    }
    match (left.op, right.op) {
        (Op::Eq, Op::Eq) => left.value != right.value,
        (Op::Eq, Op::Ne) | (Op::Ne, Op::Eq) => left.value == right.value,
        (Op::Eq, op) => !value_satisfies(&left.value, op, &right.value),
        (op, Op::Eq) => !value_satisfies(&right.value, op, &left.value),
        (lo, ro) => {
            left.value == right.value
                && matches!(
                    (lo, ro),
                    (Op::Ge, Op::Lt)
                        | (Op::Lt, Op::Ge)
                        | (Op::Gt, Op::Le)
                        | (Op::Le, Op::Gt)
                        | (Op::Gt, Op::Lt)
                        | (Op::Lt, Op::Gt)
                )
        }
    }
}

fn value_satisfies(value: &str, op: Op, bound: &str) -> bool {
    if let (Ok(v), Ok(b)) = (value.parse::<f64>(), bound.parse::<f64>()) {
        return match op {
            Op::Eq => v == b,
            Op::Ne => v != b,
            Op::Gt => v > b,
            Op::Ge => v >= b,
            Op::Lt => v < b,
            Op::Le => v <= b,
        };
    }
    match op {
        Op::Eq => value == bound,
        Op::Ne | Op::Gt | Op::Lt => value != bound,
        Op::Ge | Op::Le => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_017_lint_detects_duplicate_unconditional_transitions() {
        assert!(conditions_can_match_simultaneously("true", "true"));
        assert!(conditions_can_match_simultaneously(
            "status == 'complete'",
            "status == 'complete'"
        ));
    }

    #[test]
    fn proposal_017_lint_accepts_common_complementary_transition_pairs() {
        assert!(!conditions_can_match_simultaneously(
            "proposal_review_summary.average_score >= vars.proposal_score_target and proposal_review_summary.blocker_count == 0",
            "proposal_review_summary.average_score < vars.proposal_score_target or proposal_review_summary.blocker_count > 0"
        ));
        assert!(!conditions_can_match_simultaneously(
            "implementation_review_summary.status == vars.implementation_review_target_status",
            "implementation_review_summary.status != vars.implementation_review_target_status"
        ));
    }
}
