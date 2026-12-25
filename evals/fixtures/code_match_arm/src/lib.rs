#[derive(Debug, PartialEq)]
pub enum Outcome {
    Empty,
    Value(i32),
}

/// The largest value, or Empty when there is none.
pub fn largest(values: &[i32]) -> Outcome {
    match values.iter().max() {
        Some(v) => Outcome::Value(*v),
        None => Outcome::Value(0),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn reports_the_max() {
        assert_eq!(super::largest(&[3, 9, 4]), super::Outcome::Value(9));
    }

    #[test]
    fn empty_is_empty() {
        assert_eq!(super::largest(&[]), super::Outcome::Empty);
    }
}
