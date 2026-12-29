//! Options that a client sets for one request.

use crate::compiler::QueryError;
use crate::protocol::{Request, Value};

const OPTIONS_STRATEGY: &str =
    "org.apache.tinkerpop.gremlin.process.traversal.strategy.decoration.OptionsStrategy";

const MAX_GRAPH_NAME_BYTES: usize = 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RequestOptions {
    pub evaluation_timeout_ms: Option<u64>,
    pub batch_size: Option<usize>,
}

/// Reads the options of a request, and rejects unknown ones. Drivers send an option from `with()`
/// both in the bytecode and as a request argument; the argument applies if they differ.
pub fn request_options(request: &Request) -> Result<RequestOptions, QueryError> {
    let mut options = RequestOptions::default();
    if let Some(Value::Bytecode { sources, .. }) = request.args.get("gremlin") {
        for source in sources {
            if source.operator != "withStrategies" {
                return Err(QueryError(format!(
                    "Unsupported traversal source instruction '{}'",
                    source.operator
                )));
            }
            if source.args.is_empty() {
                return Err(QueryError("withStrategies() requires strategies".into()));
            }
            for strategy in &source.args {
                match strategy {
                    Value::Strategy {
                        class,
                        configuration,
                    } if class == OPTIONS_STRATEGY => {
                        for (name, value) in configuration {
                            options.set(name, value)?;
                        }
                    }
                    _ => {
                        return Err(QueryError(
                            "Traversal strategies other than with() options are unsupported".into(),
                        ))
                    }
                }
            }
        }
    }
    for (name, value) in &request.args {
        if !matches!(name.as_str(), "gremlin" | "aliases") {
            options.set(name, value)?;
        }
    }
    Ok(options)
}

/// Returns the graph that a request names as its traversal source, which is `g` by default.
pub fn graph_name(request: &Request) -> Result<&str, QueryError> {
    let Some(aliases) = request.args.get("aliases") else {
        return Ok("g");
    };
    let Value::Map(aliases) = aliases else {
        return Err(QueryError("Traversal aliases must be a map".into()));
    };
    let Some(Value::String(name)) = aliases.get("g").filter(|_| aliases.len() == 1) else {
        return Err(QueryError(
            "Traversal aliases must map only 'g' to the name of a graph".into(),
        ));
    };
    if !is_graph_name(name) {
        return Err(QueryError(format!(
            "Graph names must have 1 to {MAX_GRAPH_NAME_BYTES} bytes and no control characters"
        )));
    }
    Ok(name)
}

pub fn is_graph_name(name: &str) -> bool {
    (1..=MAX_GRAPH_NAME_BYTES).contains(&name.len()) && !name.chars().any(char::is_control)
}

impl RequestOptions {
    fn set(&mut self, name: &str, value: &Value) -> Result<(), QueryError> {
        match name {
            "evaluationTimeout" => {
                self.evaluation_timeout_ms = Some(positive(name, value)?);
            }
            "batchSize" => {
                self.batch_size =
                    Some(usize::try_from(positive(name, value)?).unwrap_or(usize::MAX));
            }
            "userAgent" => {}
            "materializeProperties" => {
                if value != &Value::String("tokens".into()) {
                    return Err(QueryError(
                        "materializeProperties supports only 'tokens', because elements are returned without properties"
                            .into(),
                    ));
                }
            }
            _ => {
                return Err(QueryError(format!(
                    "Unsupported request option '{}'",
                    name.chars().take(64).collect::<String>()
                )))
            }
        }
        Ok(())
    }
}

fn positive(name: &str, value: &Value) -> Result<u64, QueryError> {
    let number = match value {
        Value::Int(value) => i64::from(*value),
        Value::Long(value) => *value,
        _ => 0,
    };
    u64::try_from(number)
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| QueryError(format!("{name} must be a positive integer")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Instruction;
    use std::collections::BTreeMap;

    fn request(source: Option<(&str, &str, Value)>, args: &[(&str, Value)]) -> Request {
        let sources = source.map(|(operator, name, value)| Instruction {
            operator: operator.into(),
            args: vec![Value::Strategy {
                class: OPTIONS_STRATEGY.into(),
                configuration: BTreeMap::from([(name.to_owned(), value)]),
            }],
        });
        let bytecode = Value::Bytecode {
            steps: Vec::new(),
            sources: sources.into_iter().collect(),
        };
        let mut all = BTreeMap::from([("gremlin".to_owned(), bytecode)]);
        all.extend(
            args.iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone())),
        );
        Request {
            id: [0; 16],
            op: "bytecode".into(),
            processor: "traversal".into(),
            args: all,
        }
    }

    #[test]
    fn reads_options_from_arguments_and_the_source() {
        let source = Some(("withStrategies", "evaluationTimeout", Value::Long(9)));
        let options = request_options(&request(source.clone(), &[])).unwrap();
        assert_eq!(options.evaluation_timeout_ms, Some(9));
        assert_eq!(options.batch_size, None);
        let args = [
            ("evaluationTimeout", Value::Int(5)),
            ("batchSize", Value::Int(2)),
            ("userAgent", Value::String("test".into())),
            ("materializeProperties", Value::String("tokens".into())),
        ];
        let options = request_options(&request(source, &args)).unwrap();
        assert_eq!(options.evaluation_timeout_ms, Some(5));
        assert_eq!(options.batch_size, Some(2));
    }

    #[test]
    fn compilation_returns_validated_metadata_and_preserves_error_order() {
        use crate::{compile_request, compile_with_result_limit};

        let mut request = request(
            Some(("withStrategies", "batchSize", Value::Int(9))),
            &[
                ("batchSize", Value::Int(2)),
                (
                    "aliases",
                    Value::Map(BTreeMap::from([(
                        "g".into(),
                        Value::String("social network".into()),
                    )])),
                ),
            ],
        );
        let Some(Value::Bytecode { steps, .. }) = request.args.get_mut("gremlin") else {
            unreachable!("the test request has bytecode");
        };
        steps.push(Instruction {
            operator: "V".into(),
            args: Vec::new(),
        });

        let compiled = compile_request(&request, 20).unwrap();
        assert_eq!(compiled.graph, "social network");
        assert_eq!(compiled.options.batch_size, Some(2));
        assert_eq!(compiled.query.max_results, 20);
        assert_eq!(
            compiled.query,
            compile_with_result_limit(&request, 20).unwrap()
        );

        request.args.insert("aliases".into(), Value::Null);
        request.args.insert("batchSize".into(), Value::Int(0));
        assert_eq!(
            compile_request(&request, 20).unwrap_err().0,
            "batchSize must be a positive integer"
        );
        request.args.remove("batchSize");
        assert_eq!(
            compile_request(&request, 20).unwrap_err().0,
            "Traversal aliases must be a map"
        );
    }

    #[test]
    fn reads_the_graph_name() {
        let named = |aliases| request(None, &[("aliases", aliases)]);
        let map = |entries: &[(&str, Value)]| {
            Value::Map(
                entries
                    .iter()
                    .map(|(key, value)| ((*key).to_owned(), value.clone()))
                    .collect(),
            )
        };
        let name = |text: &str| Value::String(text.into());
        assert_eq!(graph_name(&request(None, &[])).unwrap(), "g");
        let social = named(map(&[("g", name("social network"))]));
        assert_eq!(graph_name(&social).unwrap(), "social network");
        for aliases in [
            Value::Null,
            map(&[]),
            map(&[("h", name("social"))]),
            map(&[("g", name("social")), ("h", name("fraud"))]),
            map(&[("g", Value::Int(1))]),
            map(&[("g", name(""))]),
            map(&[("g", name("a\nb"))]),
            map(&[("g", name(&"a".repeat(1025)))]),
        ] {
            assert!(graph_name(&named(aliases)).is_err());
        }
    }

    #[test]
    fn rejects_unknown_and_invalid_options() {
        for (name, value, error) in [
            ("evaluationTimeout", Value::Int(0), "positive"),
            ("evaluationTimeout", Value::Long(-1), "positive"),
            ("evaluationTimeout", Value::String("5".into()), "positive"),
            ("batchSize", Value::Int(0), "positive"),
            (
                "materializeProperties",
                Value::String("all".into()),
                "tokens",
            ),
            ("language", Value::String("x".into()), "'language'"),
        ] {
            let argument = request(None, &[(name, value.clone())]);
            let source = request(Some(("withStrategies", name, value)), &[]);
            for request in [argument, source] {
                let message = request_options(&request).unwrap_err().0;
                assert!(message.contains(error), "{message}");
            }
        }
        let without = request(Some(("withoutStrategies", "batchSize", Value::Int(1))), &[]);
        assert!(request_options(&without).is_err());
        let mut other = request(Some(("withStrategies", "batchSize", Value::Int(1))), &[]);
        if let Some(Value::Bytecode { sources, .. }) = other.args.get_mut("gremlin") {
            sources[0].args = vec![Value::Strategy {
                class: "org.apache.ReadOnlyStrategy".into(),
                configuration: BTreeMap::new(),
            }];
        }
        assert!(request_options(&other).is_err());
    }
}
