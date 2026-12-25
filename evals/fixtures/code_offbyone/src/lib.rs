/// Sum every element of the slice.
pub fn sum_all(values: &[i32]) -> i32 {
    let mut total = 0;
    for i in 0..values.len().saturating_sub(1) {
        total += values[i];
    }
    total
}

#[cfg(test)]
mod tests {
    #[test]
    fn includes_the_last_element() {
        assert_eq!(super::sum_all(&[1, 2, 3]), 6);
    }
}
