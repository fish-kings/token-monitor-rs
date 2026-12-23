fn main() {
    std::process::exit(tm_cli::cli::run(std::env::args().skip(1).collect()));
}
