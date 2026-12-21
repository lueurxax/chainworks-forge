//! Transition syntax shared by workflow admission and snapshot evaluation.
#[derive(Debug, Clone, Copy)]
pub enum CompOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}
pub enum Expression<'a> {
    Boolean(bool),
    Approval {
        granted: bool,
    },
    Connective {
        and: bool,
        left: &'a str,
        right: &'a str,
    },
    Exists(&'a str),
    Comparison {
        lhs: &'a str,
        op: CompOp,
        rhs: &'a str,
    },
}

pub fn literal(value: &str) -> Option<serde_json::Value> {
    if let Some(quote) = value.chars().next().filter(|c| matches!(c, '\'' | '"')) {
        let body = value.strip_prefix(quote)?.strip_suffix(quote)?;
        if body.contains(quote) {
            return None;
        }
        return Some(serde_json::Value::String(body.into()));
    }
    if let Ok(number) = value.parse::<i64>() {
        return Some(number.into());
    }
    if let Ok(number) = value.parse::<f64>() {
        return serde_json::Number::from_f64(number).map(Into::into);
    }
    value.parse::<bool>().ok().map(Into::into)
}

pub fn parse(condition: &str, versioned: bool) -> Option<Expression<'_>> {
    let value = if versioned {
        condition.trim()
    } else {
        condition.trim().trim_matches('"')
    };
    match value {
        "true" | "'true'" => return Some(Expression::Boolean(true)),
        "false" | "'false'" => return Some(Expression::Boolean(false)),
        "approval.granted == true" => return Some(Expression::Approval { granted: true }),
        "approval.rejected == true" => return Some(Expression::Approval { granted: false }),
        _ => (),
    }
    for (token, and) in [(" and ", true), (" or ", false)] {
        if let Some((left, right)) = split_connective(value, token) {
            return Some(Expression::Connective { and, left, right });
        }
    }
    if let Some(arg) = value
        .strip_prefix("exists(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let name = if versioned {
            let quote = arg.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
            let name = arg.strip_prefix(quote)?.strip_suffix(quote)?;
            if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
                return None;
            }
            name
        } else {
            arg.trim_matches('\'').trim_matches('"')
        };
        return Some(Expression::Exists(name));
    }
    for (token, op) in [
        (" <= ", CompOp::Le),
        (" >= ", CompOp::Ge),
        (" != ", CompOp::Ne),
        (" == ", CompOp::Eq),
        (" < ", CompOp::Lt),
        (" > ", CompOp::Gt),
    ] {
        if let Some((lhs, rhs)) = value.split_once(token) {
            return Some(Expression::Comparison {
                lhs: lhs.trim(),
                op,
                rhs: rhs.trim(),
            });
        }
    }
    None
}

fn split_connective<'a>(expr: &'a str, connective: &str) -> Option<(&'a str, &'a str)> {
    let mut depth = 0i32;
    let conn_len = connective.len();
    let bytes = expr.as_bytes();
    let conn_bytes = connective.as_bytes();

    for i in 0..bytes.len() {
        if bytes[i] == b'(' {
            depth += 1;
        } else if bytes[i] == b')' {
            depth -= 1;
        }

        if depth == 0 && i + conn_len <= bytes.len() && &bytes[i..i + conn_len] == conn_bytes {
            let lhs = expr[..i].trim();
            let rhs = expr[i + conn_len..].trim();
            if !lhs.is_empty() && !rhs.is_empty() {
                return Some((lhs, rhs));
            }
        }
    }
    None
}
