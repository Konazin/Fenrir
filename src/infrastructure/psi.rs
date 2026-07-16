use std::{collections::HashMap, fs, io, path::Path};

use thiserror::Error;

use crate::domain::metrics::{MemoryPressure, PressureLine};

#[derive(Debug, Error)]
pub enum PsiError {
    #[error("failed to read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error("memory PSI is missing the 'some' line")]
    MissingSome,
    #[error("invalid PSI line: {0}")]
    InvalidLine(String),
    #[error("invalid PSI value for {0}")]
    InvalidValue(String),
}

pub fn read_memory_pressure(path: impl AsRef<Path>) -> Result<MemoryPressure, PsiError> {
    let path = path.as_ref();
    let source = fs::read_to_string(path).map_err(|source| PsiError::Read {
        path: path.display().to_string(),
        source,
    })?;
    parse_memory_pressure(&source)
}

pub fn read_memory_pressure_optional(
    path: impl AsRef<Path>,
) -> Result<Option<MemoryPressure>, PsiError> {
    match read_memory_pressure(path) {
        Ok(pressure) => Ok(Some(pressure)),
        Err(PsiError::Read { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn parse_memory_pressure(source: &str) -> Result<MemoryPressure, PsiError> {
    let mut some = None;
    let mut full = None;
    for line in source.lines().filter(|line| !line.trim().is_empty()) {
        let (kind, parsed) = parse_line(line)?;
        match kind {
            "some" => some = Some(parsed),
            "full" => full = Some(parsed),
            _ => {}
        }
    }
    Ok(MemoryPressure {
        some: some.ok_or(PsiError::MissingSome)?,
        full,
    })
}

fn parse_line(line: &str) -> Result<(&str, PressureLine), PsiError> {
    let mut parts = line.split_whitespace();
    let kind = parts
        .next()
        .ok_or_else(|| PsiError::InvalidLine(line.to_owned()))?;
    let values = parts
        .map(|part| {
            part.split_once('=')
                .ok_or_else(|| PsiError::InvalidLine(line.to_owned()))
        })
        .collect::<Result<HashMap<_, _>, _>>()?;

    Ok((
        kind,
        PressureLine {
            avg10: parse_value(&values, "avg10")?,
            avg60: parse_value(&values, "avg60")?,
            avg300: parse_value(&values, "avg300")?,
            total_micros: parse_value(&values, "total")?,
        },
    ))
}

fn parse_value<T>(values: &HashMap<&str, &str>, key: &str) -> Result<T, PsiError>
where
    T: std::str::FromStr,
{
    values
        .get(key)
        .ok_or_else(|| PsiError::InvalidValue(key.to_owned()))?
        .parse::<T>()
        .map_err(|_| PsiError::InvalidValue(key.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::parse_memory_pressure;

    #[test]
    fn parses_some_and_full_lines() {
        let source = concat!(
            "some avg10=1.25 avg60=2.50 avg300=3.75 total=1234\n",
            "full avg10=0.10 avg60=0.20 avg300=0.30 total=456\n"
        );
        let pressure = parse_memory_pressure(source).expect("valid PSI");

        assert_eq!(pressure.some.avg10, 1.25);
        assert_eq!(pressure.some.total_micros, 1234);
        assert_eq!(pressure.full.expect("full line").avg300, 0.30);
    }

    #[test]
    fn accepts_older_kernel_format_without_full_line() {
        let pressure = parse_memory_pressure("some avg10=1.00 avg60=2.00 avg300=3.00 total=10\n")
            .expect("some-only PSI should parse");

        assert!(pressure.full.is_none());
    }
}
