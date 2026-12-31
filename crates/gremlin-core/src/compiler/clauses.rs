//! The text of the query so far. Its last `MATCH` stays open until another clause follows, so that
//! a later step can still add labels to the pattern.

use std::fmt;

/// A vertex or edge in a pattern.
#[derive(Clone, Debug)]
pub(super) struct Variable {
    name: String,
    labels: Option<String>,
    /// An earlier clause introduced this variable, so its labels belong in `WHERE`.
    bound: bool,
}

impl Variable {
    pub(super) fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            labels: None,
            bound: false,
        }
    }

    pub(super) fn bound(name: &str) -> Self {
        Self {
            bound: true,
            ..Self::new(name)
        }
    }
}

impl fmt::Display for Variable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.name)?;
        match &self.labels {
            Some(labels) => write!(formatter, ":{labels}"),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) enum Pattern {
    Vertex(Variable),
    Edge {
        from: Variable,
        edge: Variable,
        to: Variable,
        directed: bool,
    },
}

impl Pattern {
    fn variables(&mut self) -> Vec<&mut Variable> {
        match self {
            Self::Vertex(vertex) => vec![vertex],
            Self::Edge { from, edge, to, .. } => vec![from, edge, to],
        }
    }
}

impl fmt::Display for Pattern {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Vertex(vertex) => write!(formatter, "({vertex})"),
            Self::Edge {
                from,
                edge,
                to,
                directed,
            } => {
                let end = if *directed { "->" } else { "-" };
                write!(formatter, "({from})-[{edge}]{end}({to})")
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Clauses {
    /// Everything before the open pattern.
    text: String,
    open: Option<Pattern>,
}

impl Clauses {
    pub(super) fn push_match(&mut self, pattern: Pattern) {
        self.close();
        self.open = Some(pattern);
    }

    pub(super) fn push_str(&mut self, text: &str) {
        self.close();
        self.text.push_str(text);
    }

    /// Requires one of these labels in the open pattern, where FalkorDB can use its label matrices
    /// and indexes. Returns false if they need a test in `WHERE` instead.
    pub(super) fn match_labels(&mut self, variable: &str, labels: &[&str]) -> bool {
        let variable = self.open.as_mut().and_then(|pattern| {
            pattern.variables().into_iter().find(|candidate| {
                candidate.name == variable && !candidate.bound && candidate.labels.is_none()
            })
        });
        let Some(variable) = variable else {
            return false;
        };
        let mut names = Vec::with_capacity(labels.len());
        for label in labels {
            let Some(name) = quoted_label(label) else {
                return false;
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        variable.labels = Some(names.join("|"));
        true
    }

    fn close(&mut self) {
        if let Some(pattern) = self.open.take() {
            self.text.push_str(&format!("MATCH {pattern} "));
        }
    }
}

impl From<String> for Clauses {
    fn from(text: String) -> Self {
        Self { text, open: None }
    }
}

impl fmt::Display for Clauses {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.text)?;
        match &self.open {
            Some(pattern) => write!(formatter, "MATCH {pattern} "),
            None => Ok(()),
        }
    }
}

/// A label or relationship type for a pattern, unless FalkorDB cannot express it as an identifier.
fn quoted_label(label: &str) -> Option<String> {
    // FalkorDB rejects longer identifiers, and has no way to escape a backtick inside one.
    const MAX_IDENTIFIER: usize = 512;
    let plain = !label.is_empty()
        && label.len() <= MAX_IDENTIFIER
        && !label.chars().any(|ch| ch == '`' || ch.is_control());
    plain.then(|| format!("`{label}`"))
}
