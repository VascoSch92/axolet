//! What the program does, for the terminal to show, as on its tab.

/// What the program does now. Of two, the later one matters more to you.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Activity {
    /// It waits for what you want next.
    Idle,
    /// It ended what you wanted, and you may not have seen it yet.
    Done,
    /// It could not end it.
    Failed,
    Working,
    /// It goes on once you allow something or not.
    Asking,
}

impl Activity {
    /// Whether it goes on: then it is told again after a Ctrl-Z.
    pub(crate) fn goes_on(self) -> bool {
        matches!(self, Activity::Working | Activity::Asking)
    }

    /// What tells the terminal: OSC 7501, the Program Status Protocol. One
    /// that does not know it shows nothing.
    pub(crate) fn report(self) -> String {
        let state = match self {
            Activity::Idle => "idle",
            Activity::Done => "done",
            Activity::Failed => "error",
            Activity::Working => "working",
            Activity::Asking => "blocked:kind=permission",
        };
        format!("\x1b]7501;state={state}:app=axolet\x07")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_terminal_is_told_the_state_and_the_program() {
        assert_eq!(
            Activity::Working.report(),
            "\x1b]7501;state=working:app=axolet\x07"
        );
        assert_eq!(
            Activity::Asking.report(),
            "\x1b]7501;state=blocked:kind=permission:app=axolet\x07"
        );
    }
}
