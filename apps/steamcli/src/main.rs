use clap::Parser;

/// Headless Steam client: download and update games, sync Steam Cloud saves.
#[derive(Debug, Parser)]
#[command(name = "steamcli", version, about)]
struct Cli {}

fn main() -> anyhow::Result<()> {
    let _cli = Cli::parse();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
