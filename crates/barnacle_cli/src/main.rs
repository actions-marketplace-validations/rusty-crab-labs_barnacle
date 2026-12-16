fn main() -> anyhow::Result<()> {
    barnacle_cli::run_from_args(std::env::args_os())
}
