fn main() -> Result<(), Box<dyn std::error::Error>> {
    kageha_loop::harness::run(std::env::args().skip(1))
}
