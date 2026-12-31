//! Counting of events when some of them are not known.

/// Whether at least so many of the events have happened.
///
/// It is known as soon as enough of them are confirmed, or as soon as there are too few
/// even with all the unknown ones. Otherwise nothing is said.
pub fn at_least(count: usize, events: &[Option<bool>]) -> Option<bool> {
    let confirmed = events.iter().filter(|one| **one == Some(true)).count();
    let possible = events.iter().filter(|one| **one != Some(false)).count();
    if confirmed >= count {
        Some(true)
    } else if possible < count {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn j13_unknown_rain_leaves_known_what_does_not_depend_on_it() {
        let [wind, cold, rain] = [Some(true), Some(false), None];
        let counted = |events: &[_]| [1, 2, 3].map(|count| at_least(count, events));
        assert_eq!(
            counted(&[wind, cold, rain]),
            [Some(true), None, Some(false)]
        );
        assert_eq!(counted(&[None; 3]), [None; 3]);
        assert_eq!(at_least(1, &[Some(false), None]), None);
        assert_eq!(at_least(1, &[Some(false); 2]), Some(false));
    }
}
