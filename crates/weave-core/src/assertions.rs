use crate::{
    CheckRequest, EntityRef, InputError, InputErrorKind, Outcome, RequestContext, TenantId,
};

const MAX_ASSERTIONS: usize = 10_000;
const MAX_ASSERTION_BYTES: usize = 1024 * 1024;

/// One portable expected authorization decision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelAssertion {
    line: usize,
    expected: Outcome,
    request: CheckRequest,
}

impl ModelAssertion {
    /// Source line used to identify failures.
    #[must_use]
    pub const fn line(&self) -> usize {
        self.line
    }

    /// Expected outcome.
    #[must_use]
    pub const fn expected(&self) -> Outcome {
        self.expected
    }

    /// Check request exercised by this assertion.
    #[must_use]
    pub const fn request(&self) -> &CheckRequest {
        &self.request
    }
}

/// One model assertion whose actual outcome differed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssertionFailure {
    /// Assertion source line.
    pub line: usize,
    /// User-owned expected outcome.
    pub expected: Outcome,
    /// Engine outcome.
    pub actual: Outcome,
}

/// Complete bounded compatibility result for a model assertion file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AssertionReport {
    /// Assertions evaluated.
    pub checked: usize,
    /// Assertions whose outcomes differed.
    pub failures: Vec<AssertionFailure>,
}

impl AssertionReport {
    /// Returns whether every assertion matched.
    #[must_use]
    pub fn compatible(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Parses the versioned pipe-delimited assertion format.
///
/// Each data line is
/// `outcome|tenant|subject|permission|resource|name=true,name2=false`.
/// Blank lines and `#` comments are ignored; `-` means empty context.
pub fn parse_model_assertions(source: &str) -> Result<Vec<ModelAssertion>, InputError> {
    if source.len() > MAX_ASSERTION_BYTES {
        return Err(assertion_error("assertion file exceeds 1 MiB"));
    }
    let mut assertions = Vec::new();
    for (index, raw) in source.lines().enumerate() {
        let line = index.saturating_add(1);
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with('#') {
            continue;
        }
        if assertions.len() == MAX_ASSERTIONS {
            return Err(assertion_error("assertion file exceeds 10000 checks"));
        }
        let fields = raw.split('|').collect::<Vec<_>>();
        if fields.len() != 6 {
            return Err(assertion_error(format!(
                "assertion line {line} must contain six fields"
            )));
        }
        let expected = match fields[0] {
            "allow" => Outcome::Allow,
            "deny" => Outcome::Deny,
            "indeterminate" => Outcome::Indeterminate,
            _ => {
                return Err(assertion_error(format!(
                    "assertion line {line} has an invalid outcome"
                )));
            }
        };
        let mut context = RequestContext::new();
        if fields[5] != "-" {
            for entry in fields[5].split(',') {
                let (name, value) = entry.split_once('=').ok_or_else(|| {
                    assertion_error(format!("assertion line {line} has invalid context"))
                })?;
                let value = match value {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(assertion_error(format!(
                            "assertion line {line} has a non-boolean context value"
                        )));
                    }
                };
                context.insert(name, value)?;
            }
        }
        assertions.push(ModelAssertion {
            line,
            expected,
            request: CheckRequest::new(
                TenantId::new(fields[1])?,
                parse_entity(fields[2])?,
                fields[3],
                parse_entity(fields[4])?,
            )?
            .with_context(context),
        });
    }
    Ok(assertions)
}

fn parse_entity(value: &str) -> Result<EntityRef, InputError> {
    let (kind, remainder) = value
        .split_once(':')
        .ok_or_else(|| assertion_error("assertion entity must contain `:`"))?;
    match remainder.split_once('#') {
        Some((id, relation)) => EntityRef::subject_set(kind, id, relation),
        None => EntityRef::new(kind, remainder),
    }
}

fn assertion_error(message: impl Into<String>) -> InputError {
    InputError::new(InputErrorKind::InvalidAssertion, message)
}
