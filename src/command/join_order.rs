//! H2's join-order search (`org.h2.command.query.Optimizer.calculateBestPlan`): every order of the top filters up
//! to `MAX_BRUTE_FORCE_FILTERS`, otherwise `calculateBruteForceSome` (the first few positions brute forced, the
//! rest filled greedily) then `calculateGenetic` (random swaps from `new Random(0)`).
//!
//! `Optimizer.canStop` also ends the search once it has run longer than `cost * 100` microseconds; that cut-off
//! depends on the machine's speed, so it is left out: the search here always runs to its fixed bounds (at most
//! 5040 orders, or `MAX_BRUTE_FORCE`-bounded brute force plus `MAX_GENETIC` genetic steps), and its result is the
//! one H2 reaches when it is not cut short.

const MAX_BRUTE_FORCE_FILTERS: usize = 7;
const MAX_BRUTE_FORCE: usize = 2000;
const MAX_GENETIC: usize = 500;

/// The best order of `n` filters (as indexes `0..n`) and its cost. `cost` gets an order of a prefix of the filters
/// (the whole order, or the partial plans `calculateBruteForceSome` compares) and returns `Plan.calculateCost`.
pub fn best_order(n: usize, mut cost: impl FnMut(&[usize]) -> f64) -> (f64, Vec<usize>) {
    let mut search = Search { best: None };
    if n <= 1 {
        let list: Vec<usize> = (0..n).collect();
        search.test(&list, &mut cost);
    } else if n <= MAX_BRUTE_FORCE_FILTERS {
        let mut p = Permutations::new(n, n);
        while let Some(list) = p.next() {
            search.test(&list, &mut cost);
        }
    } else {
        search.brute_force_some(n, &mut cost);
        search.genetic(n, &mut cost, &mut JavaRandom::new(0));
    }
    search.best.expect("one plan is tested")
}

struct Search {
    best: Option<(f64, Vec<usize>)>,
}

impl Search {
    /// `Optimizer.testPlan`: keeps the order if it is cheaper than the best so far.
    fn test(&mut self, list: &[usize], cost: &mut impl FnMut(&[usize]) -> f64) -> bool {
        let c = cost(list);
        if self.best.as_ref().is_none_or(|b| c < b.0) {
            self.best = Some((c, list.to_vec()));
            true
        } else {
            false
        }
    }

    /// `Optimizer.calculateBruteForceSome`.
    fn brute_force_some(&mut self, n: usize, cost: &mut impl FnMut(&[usize]) -> f64) {
        let brute_force = max_brute_force_filters(n);
        let mut p = Permutations::new(n, brute_force);
        while let Some(prefix) = p.next() {
            let mut list = prefix;
            let mut used = vec![false; n];
            for &f in &list {
                used[f] = true;
            }
            // fill the remaining positions with the unused filters (greedy)
            for i in brute_force..n {
                let mut cost_part = -1.0;
                let mut best_part = None;
                list.push(usize::MAX);
                for j in 0..n {
                    if used[j] {
                        continue;
                    }
                    if i == n - 1 {
                        best_part = Some(j);
                        break;
                    }
                    list[i] = j;
                    let cost_now = cost(&list);
                    if cost_part < 0.0 || cost_now < cost_part {
                        cost_part = cost_now;
                        best_part = Some(j);
                    }
                }
                let j = best_part.expect("an unused filter remains");
                used[j] = true;
                list[i] = j;
            }
            self.test(&list, cost);
        }
    }

    /// `Optimizer.calculateGenetic`.
    fn genetic(&mut self, n: usize, cost: &mut impl FnMut(&[usize]) -> f64, random: &mut JavaRandom) {
        let mut best: Vec<usize> = vec![0; n];
        let mut list: Vec<usize>;
        let mut switched = vec![false; n * n];
        for x in 0..MAX_GENETIC {
            let mut generate_random = x & 127 == 0;
            list = best.clone();
            if !generate_random && !shuffle_two(&mut list, &mut switched, random) {
                generate_random = true;
            }
            if generate_random {
                switched.fill(false);
                best = (0..n).collect();
                shuffle_all(&mut best, random);
                list = best.clone();
            }
            if self.test(&list, cost) {
                switched.fill(false);
                best = list;
            }
        }
    }
}

/// `Optimizer.getMaxBruteForceFilters`: how many leading positions `calculateBruteForceSome` brute forces.
fn max_brute_force_filters(filter_count: usize) -> usize {
    let (mut i, mut j, mut total) = (0, filter_count, filter_count);
    while j > 0 && total * (j * (j - 1) / 2) < MAX_BRUTE_FORCE {
        j -= 1;
        total *= j;
        i += 1;
    }
    i
}

/// `Optimizer.shuffleAll`.
fn shuffle_all(f: &mut [usize], random: &mut JavaRandom) {
    for i in 0..f.len().saturating_sub(1) {
        let j = i + random.next_int((f.len() - i) as i32) as usize;
        f.swap(i, j);
    }
}

/// `Optimizer.shuffleTwo`: swaps two positions not swapped since the best order last changed.
fn shuffle_two(f: &mut [usize], switched: &mut [bool], random: &mut JavaRandom) -> bool {
    let n = f.len();
    for _ in 0..20 {
        let mut a = random.next_int(n as i32) as usize;
        let mut b = random.next_int(n as i32) as usize;
        if a == b {
            continue;
        }
        if a < b {
            std::mem::swap(&mut a, &mut b);
        }
        let s = a * n + b;
        if switched[s] {
            continue;
        }
        switched[s] = true;
        f.swap(a, b);
        return true;
    }
    false
}

/// `org.h2.util.Permutations`: the first `m` elements of the permutations of `0..n`, in its order.
struct Permutations {
    n: usize,
    m: usize,
    index: Vec<usize>,
    has_next: bool,
}

impl Permutations {
    fn new(n: usize, m: usize) -> Permutations {
        let mut p = Permutations { n, m, index: (0..n).collect(), has_next: true };
        // the elements from m to n are always kept ascending right to left
        p.reverse_after(m as isize - 1);
        p
    }

    fn next(&mut self) -> Option<Vec<usize>> {
        if !self.has_next {
            return None;
        }
        let out = self.index[..self.m].to_vec();
        self.move_index();
        Some(out)
    }

    fn move_index(&mut self) {
        let Some(i) = (0..self.n.saturating_sub(1)).rev().find(|&i| self.index[i] < self.index[i + 1]) else {
            self.has_next = false;
            return;
        };
        let mut least = i + 1;
        for j in i + 2..self.n {
            if self.index[j] < self.index[least] && self.index[j] > self.index[i] {
                least = j;
            }
        }
        self.index.swap(i, least);
        if self.m as isize - 1 > i as isize {
            self.reverse_after(i as isize);
            self.reverse_after(self.m as isize - 1);
        }
    }

    fn reverse_after(&mut self, i: isize) {
        let start = (i + 1) as usize;
        if start < self.n {
            self.index[start..].reverse();
        }
    }
}

/// `java.util.Random`, as far as `Optimizer` draws from it.
struct JavaRandom {
    seed: i64,
}

impl JavaRandom {
    const MULTIPLIER: i64 = 0x5DEECE66D;
    const MASK: i64 = (1 << 48) - 1;

    fn new(seed: i64) -> JavaRandom {
        JavaRandom { seed: (seed ^ Self::MULTIPLIER) & Self::MASK }
    }

    fn next(&mut self, bits: u32) -> i32 {
        self.seed = self.seed.wrapping_mul(Self::MULTIPLIER).wrapping_add(0xB) & Self::MASK;
        (self.seed >> (48 - bits)) as i32
    }

    /// `Random.nextInt(bound)`.
    fn next_int(&mut self, bound: i32) -> i32 {
        let mut r = self.next(31);
        let m = bound - 1;
        if bound & m == 0 {
            return ((bound as i64 * r as i64) >> 31) as i32;
        }
        let mut u = r;
        loop {
            r = u % bound;
            if u.wrapping_sub(r).wrapping_add(m) >= 0 {
                return r;
            }
            u = self.next(31);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_random_next_int_matches_java() {
        // new Random(0).nextInt(b) for b cycling through 10, 9, 8, 7, 3, 2, 16, 5 (JDK 25)
        let mut r = JavaRandom::new(0);
        let bounds = [10, 9, 8, 7, 3, 2, 16, 5];
        let got: Vec<i32> = (0..16).map(|i| r.next_int(bounds[i % bounds.len()])).collect();
        assert_eq!(got, [0, 7, 1, 2, 2, 0, 8, 1, 9, 2, 2, 2, 2, 1, 15, 4]);
    }

    #[test]
    fn permutations_in_h2_order() {
        let mut p = Permutations::new(3, 3);
        let all: Vec<Vec<usize>> = std::iter::from_fn(|| p.next()).collect();
        assert_eq!(all, [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]]);
        // m < n: each ordered prefix of length m once
        let mut p = Permutations::new(4, 2);
        let some: Vec<Vec<usize>> = std::iter::from_fn(|| p.next()).collect();
        assert_eq!(
            some,
            [[0, 1], [0, 2], [0, 3], [1, 0], [1, 2], [1, 3], [2, 0], [2, 1], [2, 3], [3, 0], [3, 1], [3, 2]]
        );
    }

    #[test]
    fn brute_force_filters_as_h2() {
        // getMaxBruteForceFilters: total * (j * (j - 1) / 2) < 2000
        assert_eq!(max_brute_force_filters(8), 2);
        assert_eq!(max_brute_force_filters(9), 1);
        assert_eq!(max_brute_force_filters(10), 1);
        assert_eq!(max_brute_force_filters(20), 0);
    }

    #[test]
    fn wide_search_is_bounded_and_finds_a_cheap_order() {
        // 12 filters: a factorial search would take 479001600 orders
        let mut calls = 0usize;
        let (cost, order) = best_order(12, |l| {
            calls += 1;
            // cheapest when the filters come in descending order
            l.iter().enumerate().map(|(pos, &f)| ((f + pos) as f64 - 11.0).abs()).sum::<f64>()
        });
        assert!(calls < 20_000, "{calls} cost evaluations");
        assert_eq!(cost, 0.0);
        assert_eq!(order, (0..12).rev().collect::<Vec<_>>());
    }
}
