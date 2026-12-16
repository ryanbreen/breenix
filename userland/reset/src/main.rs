fn main() {
    if let Err(error) = reset::restore() {
        eprintln!("reset: {error}");
        std::process::exit(1);
    }
}
