use super::*;

#[test]
fn deep_calls_resume_the_caller() {
    let vm = execute(
        "function f(n){return n<=0?0:1+f(n-1)} BEGIN{answer=f(1000)}",
        Default::default(),
    );
    assert_eq!(vm.get("answer").num(), 1000.);
}

#[test]
fn assignment_order_and_record_separator() {
    let vm = execute(
        r#"BEGIN{
        s="A"; s=s (s="B") s; result=(s=s "!")
        $0="one two"; OFS=":"; $3=++i; OFS="-"; first=$0
        NF=2; second=$0; NF=4; $4="end"; last=$0
    }"#,
        Default::default(),
    );
    assert_eq!(vm.get("result").text(), b"ABB!");
    assert_eq!(vm.get("first").text(), b"one:two:1");
    assert_eq!(vm.get("second").text(), b"one-two");
    assert_eq!(vm.get("last").text(), b"one-two--end");
}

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
fn forwarded_array_arguments_publish_writes_before_return() {
    let vm = execute(
        r#"function put(b){ b[1]=7; seen=g[1] }
    function pass(x){ put(x) }
    BEGIN{ pass(g); copy=seen; pass(a[i++]); item=a[0][1] }"#,
        Default::default(),
    );
    assert_eq!(vm.get("copy").num(), 7.);
    assert_eq!(vm.get("item").num(), 7.);
    assert_eq!(vm.get("i").num(), 1.);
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
    assert_eq!(vm.get("first").text(), b"a");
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
    assert_eq!(vm.get("reply").text(), b"through");
    assert_eq!(vm.get("line").text(), b"line");
    assert_eq!(vm.get("NR").num(), 0.);
}
