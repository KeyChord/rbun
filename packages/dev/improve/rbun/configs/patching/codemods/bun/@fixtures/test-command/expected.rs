//! `bun test` (trimmed fixture).
pub(crate) struct CommandLineReporter {
    pub(crate) jest: TestRunner,
    is_shard: bool,
}

pub(crate) struct TestCommand;

// [rbun patch] `bun:test` for rbun, next to `TestCommand::exec` because it fills in
// private fields of the reporter.
#[path = "test_command_embed.rs"]
pub(crate) mod embed;

impl TestCommand {
    pub(crate) fn exec(ctx: Command::Context) -> crate::Result<()> {
        Ok(())
    }
}
