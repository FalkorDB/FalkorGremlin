//! Options that a client sets for one request.

use crate::compiler::QueryError;
use crate::protocol::{Request, Value};

const OPTIONS_STRATEGY: &str =
    "org.apache.tinkerpop.gremlin.process.traversal.strategy.decoration.OptionsStrategy";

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
