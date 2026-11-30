//! Display formatting shared by the UI and the client.
//!
//! One place so the same number never appears in two shapes: the sidebar said
//! `5469` while a page summary said `5,469`.

/// `5469` becomes `5,469`.
pub fn group_digits(value: usize) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_thousands() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(9), "9");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1_000), "1,000");
        assert_eq!(group_digits(5_469), "5,469");
        assert_eq!(group_digits(1_234_567), "1,234,567");
    }
}
