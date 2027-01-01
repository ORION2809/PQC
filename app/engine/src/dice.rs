//! For tests in which chance says what comes when.

/// The same numbers each time.
pub(crate) struct Dice(pub(crate) u64);

impl Dice {
    pub(crate) fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }

    pub(crate) fn one_of<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.roll(all.len() as u64) as usize].clone()
    }

    /// All of them in some order, and a few of them more than once.
    pub(crate) fn shuffled<T: Clone>(&mut self, all: &[T]) -> Vec<T> {
        let mut some = all.to_vec();
        for _ in 0..self.roll(3) {
            some.push(self.one_of(all));
        }
        for last in (1..some.len()).rev() {
            let other = self.roll(last as u64 + 1) as usize;
            some.swap(last, other);
        }
        some
    }
}
