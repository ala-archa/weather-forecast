use super::UtcInstant;

/// The last version of every thing. The versions come in the order of their arrival, and
/// `of` tells the name of the thing and when the version was made. An old one that comes
/// late does not replace a newer one.
pub(crate) fn last_versions<T, K: PartialEq>(
    found: impl IntoIterator<Item = T>,
    of: impl Fn(&T) -> (K, UtcInstant),
) -> Vec<T> {
    let mut last: Vec<T> = Vec::new();
    for one in found {
        let (name, made_at) = of(&one);
        let same = last.iter_mut().find(|other| of(other).0 == name);
        match same {
            Some(other) if of(other).1 <= made_at => *other = one,
            Some(_) => {}
            None => last.push(one),
        }
    }
    last
}
