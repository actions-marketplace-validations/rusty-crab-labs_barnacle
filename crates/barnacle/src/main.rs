fn main() -> anyhow::Result<()> {
    barnacle::run_from_args(std::env::args_os())
}
