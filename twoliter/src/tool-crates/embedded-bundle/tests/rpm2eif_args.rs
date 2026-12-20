use std::path::PathBuf;
use std::process::Command;

#[test]
fn rpm2eif_args_bash_tests() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("embedded/tests/test_rpm2eif_args.sh");

    assert!(
        script.is_file(),
        "test_rpm2eif_args.sh not found at {}",
        script.display(),
    );

    let output = Command::new("bash")
        .arg(&script)
        .output()
        .expect("failed to invoke bash");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    println!("--- test_rpm2eif_args.sh stdout ---\n{stdout}");
    if !stderr.is_empty() {
        println!("--- test_rpm2eif_args.sh stderr ---\n{stderr}");
    }

    assert!(
        output.status.success(),
        "test_rpm2eif_args.sh failed with status {:?}",
        output.status,
    );
}
