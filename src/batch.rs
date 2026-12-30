/// The k-th of n parts, counted from 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Batch {
    pub k: usize,
    pub n: usize,
}

/// The items of one batch of about 1/n of the runs. Batch k of n holds batches (k-1)m+1 to km of nm.
pub fn batch_of<T: Clone>(items: &[T], runs: impl Fn(&T) -> usize, Batch { k, n }: Batch) -> Vec<T> {
    let total: usize = items.iter().map(&runs).sum();
    let mut before = 0;
    let mut found = Vec::new();
    for item in items {
        if before as u128 * n as u128 / total.max(1) as u128 == k as u128 - 1 {
            found.push(item.clone());
        }
        before += runs(item);
    }
    found
}

/// The fewest batches that cut `batch` into ones of at most `most` runs, or none if an item has more.
pub fn split<T: Clone>(items: &[T], runs: impl Fn(&T) -> usize, Batch { k, n }: Batch, most: f64) -> Option<Vec<String>> {
    if items.iter().any(|item| runs(item) as f64 > most) {
        return None;
    }
    (1..).find_map(|m| {
        let parts: Vec<(String, usize)> = (1..=m)
            .map(|index| Batch { k: (k - 1) * m + index, n: n * m })
            .map(|part| (format!("{}/{}", part.k, part.n), batch_of(items, &runs, part).iter().map(&runs).sum()))
            .filter(|(_, runs)| *runs > 0)
            .collect();
        parts.iter().all(|(_, runs)| *runs as f64 <= most).then(|| parts.into_iter().map(|(name, _)| name).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(runs: &[usize], k: usize, n: usize) -> Vec<usize> {
        let items: Vec<(usize, usize)> = runs.iter().copied().enumerate().collect();
        batch_of(&items, |(_, runs)| *runs, Batch { k, n }).into_iter().map(|(index, _)| index).collect()
    }

    fn cut(runs: &[usize], k: usize, n: usize, most: f64) -> Option<Vec<String>> {
        split(runs, |runs| *runs, Batch { k, n }, most)
    }

    #[test]
    fn cuts_the_items_into_runs_of_about_the_same_work_each_in_one_batch() {
        let all = [1, 1, 1, 1, 4, 1, 1, 2];
        assert_eq!([1, 2, 3].map(|k| batch(&all, k, 3)), [vec![0, 1, 2, 3], vec![4], vec![5, 6, 7]]);
        assert_eq!(batch(&all, 1, 1), [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn holds_the_same_items_when_each_batch_is_cut_again() {
        let all = [3, 1, 4, 1, 5, 9, 2, 6];
        for k in [1, 2, 3] {
            assert_eq!([batch(&all, 2 * k - 1, 6), batch(&all, 2 * k, 6)].concat(), batch(&all, k, 3));
        }
    }

    #[test]
    fn finds_the_fewest_batches_of_at_most_so_many_runs_and_leaves_out_empty_ones() {
        assert_eq!(cut(&[1, 1, 1, 1], 1, 1, 2.0).unwrap(), ["1/2", "2/2"]);
        assert_eq!(cut(&[1, 1, 1, 1], 2, 2, 1.0).unwrap(), ["3/4", "4/4"]);
        assert_eq!(cut(&[5, 1], 1, 1, 5.0).unwrap(), ["1/2", "2/2"]);
        assert_eq!(cut(&[1, 8, 1], 1, 1, 8.0).unwrap(), ["1/10", "2/10", "10/10"]);
    }

    #[test]
    fn finds_none_when_one_item_is_too_much_by_itself() {
        assert_eq!(cut(&[1, 3], 1, 1, 2.0), None);
    }
}
