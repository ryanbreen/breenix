use breenix_suite::suite::suite;

fn main() {
    let fixture = suite("console", "Setup failure fixture", &[]);
    fixture.setup(|| Err("device unavailable\nsetup stopped".into()));
    panic!("setup returned control to the suite before case execution");
}
