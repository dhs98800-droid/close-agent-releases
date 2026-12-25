pub fn percent(part: u32, whole: u32) -> u32 {
    if whole == 0 {
        return 0;
    }
    clamp01(part * 100 / whole)
}

#[cfg(test)]
mod tests {
    #[test]
    fn clamps_at_one_hundred() {
        assert_eq!(super::percent(150, 100), 100);
    }

    #[test]
    fn plain_ratio() {
        assert_eq!(super::percent(25, 100), 25);
    }
}
