use std::process::{Command, Output};

fn run(input: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_todotree"))
        .args(["-i", &format!("tests/dependency-loops/{input}.md")])
        .args(args)
        .output()
        .unwrap()
}

fn assert_loop(output: Output) {
    assert!(!output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("ERR-002"),
        "{output:?}"
    );
}

#[test]
fn disconnected_cycle_is_not_silently_omitted() {
    assert_loop(run("mixed", &[]));
}

#[test]
fn display_depth_does_not_hide_reachable_cycle() {
    assert_loop(run("reachable", &["-d", "1"]));
    assert_loop(run("reachable", &["-d", "1", "second"]));
}

#[test]
fn shared_dependencies_are_not_cycles() {
    let output = run("diamond", &["-C"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("shared"));
}

#[test]
fn explicitly_selected_independent_task_can_still_be_viewed() {
    let output = run("mixed", &["-C", "independent"]);
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("independent"));
}
