//! Building test programs out of many similar items.

/// `n` items made by `item`, separated by `sep`.
pub fn join(n: usize, sep: &str, item: impl Fn(usize) -> String) -> String {
    (0..n).map(item).collect::<Vec<_>>().join(sep)
}
