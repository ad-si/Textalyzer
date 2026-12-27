extern crate textalyzer;

use std::path::Path;
use std::process::Command;

#[test]
fn histogram_combines_canonically_equivalent_words() {
  let file = tempfile::NamedTempFile::new().unwrap();
  std::fs::write(file.path(), "Café Cafe\u{301} ﬁ fi").unwrap();

  let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
    .args(["histogram", "--json", "--case-sensitive"])
    .arg(file.path())
    .output()
    .unwrap();

  assert!(output.status.success(), "{:?}", output.stderr);
  let histogram: serde_json::Value =
    serde_json::from_slice(&output.stdout).unwrap();
  assert_eq!(
    histogram,
    serde_json::json!([
      {"word": "Café", "count": 2},
      {"word": "fi", "count": 1},
      {"word": "ﬁ", "count": 1},
    ])
  );
}

#[test]
fn it_can_be_called_with_histogram_args() {
  // Build paths correctly
  let root_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
  let example_path = root_dir.join("examples/1984.txt");

  let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
    .args(&["histogram", example_path.to_str().unwrap()])
    .output()
    .expect("failed to execute process");

  assert_eq!(
    String::from_utf8_lossy(&output.stdout).len(),
    239926,
    "\n\nERROR:\n{}",
    String::from_utf8_lossy(&output.stderr),
  );
}

#[test]
fn it_can_be_called_with_duplication_multiple_paths() {
  // Build paths correctly
  let root_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
  let example_path1 = root_dir.join("examples/duplicates.py");
  let example_path2 = root_dir.join("examples/herr_von_ribbeck.txt");

  let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
    .args(&[
      "duplication",
      example_path1.to_str().unwrap(),
      example_path2.to_str().unwrap(),
    ])
    .output()
    .expect("failed to execute process");

  // Verify we get output that contains duplication information
  let output_str = String::from_utf8_lossy(&output.stdout);
  assert!(
    output_str.contains("Scanning") && !output_str.contains("Error"),
    "\n\nERROR or unexpected output:\n{}",
    String::from_utf8_lossy(&output.stderr),
  );
}

#[test]
fn json_output_is_valid_for_files_and_directories() {
  let root_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();

  for subcommand in ["histogram", "duplication", "line-length"] {
    for path in ["examples/duplicates.py", "examples"] {
      let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
        .args([subcommand, "--json"])
        .arg(root_dir.join(path))
        .output()
        .unwrap();

      assert!(output.status.success(), "{subcommand} {path}");
      let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{subcommand} {path}: {error}"));
      assert!(!json.as_array().unwrap().is_empty(), "{subcommand} {path}");
    }
  }
}

#[test]
fn duplication_does_not_count_the_same_file_twice() {
  let dir = tempfile::tempdir().unwrap();
  let sub = dir.path().join("sub");
  std::fs::create_dir(&sub).unwrap();
  let file = sub.join("unique.txt");
  let text = "unique first line\nunique second line\nunique third line\n";
  std::fs::write(&file, text).unwrap();

  let scan = || {
    let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
      .current_dir(dir.path())
      .args(["duplication", "--json", ".", "sub", "./sub/unique.txt"])
      .output()
      .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
  };

  assert_eq!(scan(), serde_json::json!([]));

  std::fs::write(sub.join("copy.txt"), text).unwrap();
  let result = scan();
  let duplicates = result.as_array().unwrap();
  assert_eq!(duplicates.len(), 1);
  let locations = duplicates[0]["locations"].as_array().unwrap();
  assert_eq!(locations.len(), 2);
  assert_ne!(locations[0]["path"], locations[1]["path"]);
}

#[test]
fn overlapping_paths_do_not_change_the_counts() {
  let dir = tempfile::tempdir().unwrap();
  let sub = dir.path().join("sub");
  std::fs::create_dir(&sub).unwrap();
  std::fs::write(sub.join("file.txt"), "one two two\n").unwrap();

  for subcommand in ["histogram", "line-length"] {
    let scan = |paths: &[&str]| {
      let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
        .current_dir(dir.path())
        .args([subcommand, "--json"])
        .args(paths)
        .output()
        .unwrap();
      assert!(output.status.success(), "{:?}", output.stderr);
      serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
    };

    assert_eq!(
      scan(&["."]),
      scan(&[".", "sub", "./sub/file.txt"]),
      "{subcommand}"
    );
  }
}

#[cfg(unix)]
#[test]
fn duplication_reports_the_real_file_instead_of_its_symlink() {
  let dir = tempfile::tempdir().unwrap();
  let text = "unique first line\nunique second line\nunique third line\n";
  std::fs::write(dir.path().join("real.txt"), text).unwrap();
  // Sorted before the real file
  std::os::unix::fs::symlink("real.txt", dir.path().join("link.txt")).unwrap();

  let scan = || {
    let output = Command::new(env!("CARGO_BIN_EXE_textalyzer"))
      .current_dir(dir.path())
      .args(["duplication", "--json", "."])
      .output()
      .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap()
  };

  assert_eq!(scan(), serde_json::json!([]));

  std::fs::write(dir.path().join("copy.txt"), text).unwrap();
  let result = scan();
  assert_eq!(
    result[0]["locations"],
    serde_json::json!([
      {"path": "./copy.txt", "line": 1},
      {"path": "./real.txt", "line": 1},
    ])
  );
}
