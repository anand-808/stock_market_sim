//! Whether this thread is answering the guest: a second login that may look at the desk and change nothing.
//!
//! The server decides what a guest may ask for (`server::guest`) and sets this around the answer. Code further down that
//! would fetch, save, tell or move something for a reader asks [`on`] and leaves it out: a guest sees what the desk has,
//! and the desk goes on as if nobody were looking.

use std::cell::Cell;
use std::marker::PhantomData;

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
}

/// The thread serves the guest until this is dropped.
pub struct Serving {
    before: bool,
    /// stays on its thread
    _here: PhantomData<*const ()>,
}

pub fn serve() -> Serving {
    Serving { before: ON.with(|c| c.replace(true)), _here: PhantomData }
}

pub fn on() -> bool {
    ON.with(Cell::get)
}

impl Drop for Serving {
    fn drop(&mut self) {
        ON.with(|c| c.set(self.before));
    }
}

/// Runs `f` as the desk itself, for the one thing a guest may set off: the first prices of a desk that has none yet.
pub fn as_desk<T>(f: impl FnOnce() -> T) -> T {
    struct Back(bool);
    impl Drop for Back {
        fn drop(&mut self) {
            ON.with(|c| c.set(self.0));
        }
    }
    let _back = Back(ON.with(|c| c.replace(false)));
    f()
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_this_thread_and_only_while_it_lasts() {
        assert!(!super::on());
        {
            let _g = super::serve();
            assert!(super::on());
            assert!(!std::thread::spawn(super::on).join().unwrap());
            assert!(!super::as_desk(super::on));
            assert!(super::on());
        }
        assert!(!super::on());
    }
}
