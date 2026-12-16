use super::*;

fn execute(source: &str, cfg: cli::Config) -> Vm {
    let mut vm = Vm::new(cfg, parser::parse(source).unwrap());
    vm.execute().unwrap();
    vm
}

#[test]
fn array_aliases_share_first_insertion() {
    let vm = execute(
        "function put(a,b){a[1]=42; return b[1]} BEGIN{answer=put(x,x)}",
        Default::default(),
    );
    assert_eq!(vm.get("answer").num(), 42.);
}

#[test]
fn traditional_field_variables_are_ordinary_scalars() {
    let vm = execute(
        r#"BEGIN { FS=":"; FPAT="[0-9]+"; $0="a:23"; first=$1 }"#,
        cli::Config {
            traditional: true,
            ..Default::default()
        },
    );
    assert_eq!(vm.get("first").text(), "a");
}

#[test]
fn coprocess_half_close_and_pipe_input() {
    let vm = execute(
        r#"BEGIN {
        cmd="cat"
        print "through" |& cmd
        close(cmd,"to")
        cmd |& getline reply
        close(cmd)
        cmd="printf line"
        cmd | getline line
        close(cmd)
    }"#,
        Default::default(),
    );
    assert_eq!(vm.get("reply").text(), "through");
    assert_eq!(vm.get("line").text(), "line");
    assert_eq!(vm.get("NR").num(), 0.);
}
