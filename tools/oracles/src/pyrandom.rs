//! Python's `random.Random`: MT19937 seeded with `init_by_array([seed])`,
//! plus the methods the old generator scripts used. Each method follows
//! CPython's own algorithm (`random()`, `getrandbits()`, `_randbelow()`,
//! `randrange()`, `choice()`, `sample()`), so the same seed gives the same
//! values. The committed vector files came from those scripts, so the Rust
//! ports use this type to draw the same inputs.

use rand_mt::Mt;

pub struct PyRandom(Mt);

impl PyRandom {
    pub fn new(seed: u32) -> Self {
        PyRandom(Mt::new_with_key([seed]))
    }

    /// `random()`: a double in [0, 1) from two 32-bit draws.
    pub fn random(&mut self) -> f64 {
        let a = u64::from(self.0.next_u32() >> 5);
        let b = u64::from(self.0.next_u32() >> 6);
        (a as f64 * 67_108_864.0 + b as f64) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// `_randbelow(n)`: bits drawn from the top of a 32-bit word, until the
    /// value is below `n`. `n` is at most `u32::MAX`.
    pub fn randbelow(&mut self, n: usize) -> usize {
        assert!(n > 0 && n <= u32::MAX as usize);
        let bits = usize::BITS - n.leading_zeros();
        loop {
            let r = (self.0.next_u32() >> (32 - bits)) as usize;
            if r < n {
                return r;
            }
        }
    }

    /// `randint(a, b)`, both ends included.
    pub fn randint(&mut self, a: usize, b: usize) -> usize {
        a + self.randbelow(b - a + 1)
    }

    /// `randint(a, b)` for a range that holds negative numbers.
    pub fn randint_i(&mut self, a: i64, b: i64) -> i64 {
        a + self.randbelow((b - a + 1) as usize) as i64
    }

    /// `randrange(n)`.
    pub fn randrange(&mut self, n: usize) -> usize {
        self.randbelow(n)
    }

    /// `getrandbits(k)` for `k` from 1 to 32: the top `k` bits of one word.
    pub fn getrandbits(&mut self, k: u32) -> u32 {
        assert!((1..=32).contains(&k));
        self.0.next_u32() >> (32 - k)
    }

    /// `uniform(a, b)`.
    pub fn uniform(&mut self, a: f64, b: f64) -> f64 {
        a + (b - a) * self.random()
    }

    /// `shuffle(x)`: a Fisher-Yates pass from the end.
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        for i in (1..v.len()).rev() {
            let j = self.randbelow(i + 1);
            v.swap(i, j);
        }
    }

    /// `random() < p`.
    pub fn chance(&mut self, p: f64) -> bool {
        self.random() < p
    }

    /// `choice(seq)`.
    pub fn choice<'a, T>(&mut self, seq: &'a [T]) -> &'a T {
        &seq[self.randbelow(seq.len())]
    }

    /// `choice(s)` for a string, by character.
    pub fn choice_char(&mut self, s: &str) -> char {
        let n = s.chars().count();
        s.chars().nth(self.randbelow(n)).unwrap()
    }

    /// `sample(population, k)`. Small populations use a shrinking pool;
    /// large ones use a set of chosen indexes. CPython picks by size.
    pub fn sample<T: Clone>(&mut self, population: &[T], k: usize) -> Vec<T> {
        let n = population.len();
        assert!(k <= n);
        let mut setsize: usize = 21;
        if k > 5 {
            // 4 ** ceil(log(k * 3, 4))
            let mut power = 1;
            while power < k * 3 {
                power *= 4;
            }
            setsize += power;
        }
        let mut result = Vec::with_capacity(k);
        if n <= setsize {
            let mut pool: Vec<T> = population.to_vec();
            for i in 0..k {
                let j = self.randbelow(n - i);
                result.push(pool[j].clone());
                pool[j] = pool[n - i - 1].clone();
            }
        } else {
            let mut selected: Vec<usize> = Vec::with_capacity(k);
            for _ in 0..k {
                let mut j = self.randbelow(n);
                while selected.contains(&j) {
                    j = self.randbelow(n);
                }
                selected.push(j);
                result.push(population[j].clone());
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Known values of Python's `random.seed(42)` then `random.random()`.
    #[test]
    fn random_matches_python_seed_42() {
        let mut rng = PyRandom::new(42);
        let got: Vec<f64> = (0..3).map(|_| rng.random()).collect();
        assert_eq!(
            got,
            [
                0.6394267984578837,
                0.025010755222666936,
                0.27502931836911926
            ]
        );
    }

    /// `random.seed(42); [random.randint(1, 100) for _ in range(10)]`.
    #[test]
    fn randint_matches_python_seed_42() {
        let mut rng = PyRandom::new(42);
        let got: Vec<usize> = (0..10).map(|_| rng.randint(1, 100)).collect();
        assert_eq!(got, [82, 15, 4, 95, 36, 32, 29, 18, 95, 14]);
    }

    /// `random.seed(42); random.sample(range(100), 3)` takes the set path;
    /// `random.sample(range(10), 3)` takes the pool path.
    #[test]
    fn sample_matches_python_on_both_paths() {
        let big: Vec<usize> = (0..100).collect();
        assert_eq!(PyRandom::new(42).sample(&big, 3), [81, 14, 3]);
        let small: Vec<usize> = (0..10).collect();
        assert_eq!(PyRandom::new(42).sample(&small, 3), [1, 0, 4]);
    }

    /// `random.seed(42); random.getrandbits(32)` is the first word of the
    /// generator, and `random()` is made from the same word.
    #[test]
    fn getrandbits_is_the_top_of_one_word() {
        assert_eq!(PyRandom::new(42).getrandbits(32), 2746317213);
        assert_eq!(PyRandom::new(42).getrandbits(8), 2746317213 >> 24);
    }

    /// `random.seed(42); x = list(range(10)); random.shuffle(x)`. The last
    /// three values are the three draws of `sample(range(10), 3)` above.
    #[test]
    fn shuffle_matches_python_seed_42() {
        let mut x: Vec<usize> = (0..10).collect();
        PyRandom::new(42).shuffle(&mut x);
        assert_eq!(x, [7, 3, 2, 8, 5, 6, 9, 4, 0, 1]);
    }

    #[test]
    fn uniform_and_randint_i_follow_the_definitions() {
        let mut a = PyRandom::new(42);
        assert_eq!(a.uniform(1.0, 500.0), 1.0 + 499.0 * 0.6394267984578837);
        let mut b = PyRandom::new(42);
        // randbelow(11) takes the top 4 bits of the first word: 10.
        assert_eq!(b.randint_i(-5, 5), 5);
    }
}
