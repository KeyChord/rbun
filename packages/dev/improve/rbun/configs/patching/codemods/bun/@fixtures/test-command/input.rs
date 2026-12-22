//! `bun test` (trimmed fixture).
pub(crate) struct CommandLineReporter {
    pub(crate) jest: TestRunner,
    is_shard: bool,
}

pub(crate) struct TestCommand;

impl TestCommand {
    pub(crate) fn exec(ctx: Command::Context) -> crate::Result<()> {
        Ok(())
    }
}
