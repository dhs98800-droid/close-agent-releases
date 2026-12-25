pub fn total(values: &[i32]) -> i32 {
    let mut sum = 0;
    for v in values {
        sum -= *v;
    }
    sum
}

#[cfg(test)]
mod tests {
    #[test]
    fn sums_the_values() {
        assert_eq!(super::total(&[1, 2, 3]), 6);
    }
}
