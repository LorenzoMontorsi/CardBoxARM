//! Where there is no translator the interpreter does everything.

use super::Interpreter;

pub(super) struct Jit {
    pub(super) on: bool,
    pub(super) turn: usize,
}

impl Jit {
    pub(super) fn new() -> Self {
        Jit {
            on: false,
            turn: 16,
        }
    }

    pub(super) fn forget_jumps(&mut self) {}

    pub(super) fn forget_private_jumps(&mut self) {}

    pub(super) fn forget_page_jumps(&mut self, _: u64) {}
}

impl Interpreter {
    pub(super) fn has_code(&self, _: *mut u8) -> bool {
        false
    }

    pub(super) fn keeps_code(&mut self, _: *mut u8, _: usize, _: usize) -> bool {
        false
    }

    pub(super) fn guard_pages(&mut self) {}

    pub(super) fn jit_report(&self) {}

    pub(super) fn forget_code(&mut self) {}

    pub(super) fn jit_run(&mut self, left: u32) -> u32 {
        left
    }
}
