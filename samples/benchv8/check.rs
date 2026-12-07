const EXPECTED: &str = include_str!("bench/expected.tsv");

pub fn verify(name: &str, actual: &str) -> Result<(), String> {
    let expected = EXPECTED
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find_map(|(case, result)| (case == name).then_some(result))
        .ok_or_else(|| format!("{name}: missing reference result"))?;
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{name}: expected {expected}, got {actual}"))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn identical_errors_cannot_pass_as_answers() {
        assert!(super::verify("fib", "196418").is_ok());
        assert!(super::verify("fib", "crashed").is_err());
        assert!(super::verify("fib", "0").is_err());
        assert!(super::verify("missing", "196418").is_err());
    }
}
