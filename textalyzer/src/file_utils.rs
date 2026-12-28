use crate::types::{FileEntry, LineEntry, MappedContent};
use colored::Colorize;
use ignore::WalkBuilder;
use ignore::WalkState;
use memmap2::MmapOptions;
use rayon::prelude::*;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Merge lines from multiple files that pass the given filter
/// into a single list. Works with both memory mapped and string content.
pub fn merge_file_lines(
  filter: &dyn Fn(&&str) -> bool,
  files: Vec<FileEntry>,
) -> Vec<LineEntry> {
  files
    .iter()
    .flat_map(|file| {
      // Process based on content type
      match &file.content {
        MappedContent::Mapped(mmap) => {
          // Convert mmap to string slice
          if let Ok(content) = std::str::from_utf8(mmap) {
            // Process the content by lines
            content
              .lines()
              .enumerate()
              .filter(|(_num, line)| !line.trim().is_empty() && filter(line))
              .map(move |(num, line)| LineEntry {
                file_name: file.name.clone(),
                line_number: (num as u32 + 1),
                content: line.trim().to_string(),
              })
              .collect::<Vec<_>>()
          } else {
            // Skip invalid UTF-8 content
            Vec::new()
          }
        }
        MappedContent::String(content) => {
          // Process string content
          content
            .lines()
            .enumerate()
            .filter(|(_num, line)| !line.trim().is_empty() && filter(line))
            .map(move |(num, line)| LineEntry {
              file_name: file.name.clone(),
              line_number: (num as u32 + 1),
              content: line.trim().to_string(),
            })
            .collect::<Vec<_>>()
        }
      }
    })
    .collect()
}

/// Maximum number of threads for file system access.
/// More threads mostly add kernel lock contention instead of throughput.
const MAX_IO_THREADS: usize = 8;

fn io_threads() -> usize {
  rayon::current_num_threads().clamp(1, MAX_IO_THREADS)
}

/// Run a function in a thread pool sized for file system access
fn with_io_pool<R: Send>(function: impl FnOnce() -> R + Send) -> R {
  let pool = rayon::ThreadPoolBuilder::new()
    .num_threads(io_threads())
    .build();
  match pool {
    Ok(pool) => pool.install(function),
    Err(_) => function(),
  }
}

/// Collect the files at the given paths, walking directories recursively.
/// Each file is returned only once, even if the paths overlap.
/// Unless `json` is set, progress messages are written to `output_stream`.
pub fn collect_files<W: Write>(
  paths: &[String],
  json: bool,
  output_stream: &mut W,
) -> Result<Vec<PathBuf>, Box<dyn Error>> {
  let mut all_files = Vec::new();
  let mut scanned_dirs = 0;

  for path_str in paths {
    let path = Path::new(path_str);

    if path.is_file() {
      all_files.push((path.to_path_buf(), false));
    } else if path.is_dir() {
      let files = find_all_files(path)?;
      if !json {
        writeln!(
          output_stream,
          "{}",
          format!(
            "🔎 Scanning {} files in directory: {}",
            files.len(),
            path.display()
          )
          .bold()
        )?;
      }
      all_files.extend(files.into_iter().map(|file| (file, true)));
      scanned_dirs += 1;
    } else {
      return Err(format!("Path does not exist: {}", path.display()).into());
    }
  }

  let all_files = remove_repeated_files(all_files);

  if all_files.is_empty() {
    return Err("No valid files found in the specified paths".into());
  }

  if !json && scanned_dirs == 0 {
    writeln!(
      output_stream,
      "{}",
      format!("🔎 Scanning {} file(s)", all_files.len()).bold()
    )?;
  }

  Ok(all_files)
}

/// Resolve paths to their canonical form, falling back to the path itself.
/// `canonicalize` is slow, so for files found by walking a directory
/// only the parent directories are resolved, once each.
/// Paths given by the user (`is_walked` is false) are always fully resolved,
/// as their spelling can differ on case-insensitive file systems.
fn resolve_paths(files: &[(PathBuf, bool)]) -> Vec<PathBuf> {
  let canonicalize =
    |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());

  let parents: HashSet<&Path> = files
    .iter()
    .filter(|(_, is_walked)| *is_walked)
    .filter_map(|(path, _)| path.parent())
    .collect();

  with_io_pool(|| {
    let resolved_parents: HashMap<&Path, PathBuf> = parents
      .into_par_iter()
      .map(|parent| (parent, canonicalize(parent)))
      .collect();

    files
      .par_iter()
      .map(|(path, is_walked)| {
        let parent = path.parent().and_then(|p| resolved_parents.get(p));
        match (parent, path.file_name()) {
          (Some(parent), Some(name)) if *is_walked && !path.is_symlink() => {
            parent.join(name)
          }
          _ => canonicalize(path),
        }
      })
      .collect()
  })
}

/// Keep one path per file, comparing resolved paths.
/// The first path wins, but a regular path is preferred over a symlink.
/// Hard links have distinct resolved paths and are therefore all kept.
fn remove_repeated_files(files: Vec<(PathBuf, bool)>) -> Vec<PathBuf> {
  let resolved = resolve_paths(&files);

  let mut unique: Vec<PathBuf> = Vec::with_capacity(files.len());
  let mut indices = HashMap::with_capacity(files.len());
  for ((path, _), resolved) in files.into_iter().zip(resolved) {
    match indices.entry(resolved) {
      Entry::Vacant(entry) => {
        entry.insert(unique.len());
        unique.push(path);
      }
      Entry::Occupied(entry) => {
        let kept = &mut unique[*entry.get()];
        if kept.is_symlink() && !path.is_symlink() {
          *kept = path;
        }
      }
    }
  }
  unique
}

/// Recursively find all files in a directory using the ignore crate.
/// This respects .gitignore, .ignore, and other standard ignore files.
/// The directory is walked in parallel and the result is sorted.
pub fn find_all_files(dir: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
  let files = Mutex::new(Vec::new());

  WalkBuilder::new(dir)
    .git_global(true) // Use global gitignore
    .git_ignore(true) // Use git ignore
    .ignore(true) // Use .ignore files
    .git_exclude(true) // Use git exclude
    .filter_entry(|e| e.file_name() != ".git")
    .threads(io_threads())
    .build_parallel()
    .run(|| {
      // Flushed to `files` when the visitor is dropped
      let mut batch = Batch {
        local: Vec::new(),
        files: &files,
      };
      Box::new(move |result| {
        match result {
          Ok(entry) => {
            let is_file = match entry.file_type() {
              Some(file_type) if file_type.is_file() => true,
              // Symlinks given as root or followed: resolve them
              Some(file_type) if file_type.is_symlink() => {
                entry.path().is_file()
              }
              Some(_) => false,
              None => entry.path().is_file(),
            };
            if is_file {
              batch.local.push(entry.into_path());
            }
          }
          Err(err) => {
            // Log error but continue with other files
            eprintln!("Error accessing path: {err}");
          }
        }
        WalkState::Continue
      })
    });

  let mut files = files.into_inner().unwrap();
  files.sort_unstable();
  Ok(files)
}

/// Collects paths per walker thread and adds them
/// to the shared list once the thread is done
struct Batch<'a> {
  local: Vec<PathBuf>,
  files: &'a Mutex<Vec<PathBuf>>,
}

impl Drop for Batch<'_> {
  fn drop(&mut self) {
    self.files.lock().unwrap().append(&mut self.local);
  }
}

/// Files smaller than this are read into memory instead of being memory
/// mapped, because mapping has a high fixed cost per file
const MMAP_MIN_SIZE: u64 = 1024 * 1024;

/// Load a single text file.
/// Returns None for unreadable, binary (containing NUL bytes),
/// or non-UTF-8 files.
fn load_file(path: &Path) -> Option<FileEntry> {
  let name = path.to_string_lossy().into_owned();
  let file = File::open(path).ok()?;
  let len = file.metadata().ok()?.len();

  if len >= MMAP_MIN_SIZE {
    // SAFETY: The file could be modified while mapped.
    // This is accepted as for any other memory mapping tool.
    if let Ok(mmap) = unsafe { MmapOptions::new().map(&file) } {
      if mmap.contains(&0) || std::str::from_utf8(&mmap).is_err() {
        return None;
      }
      return Some(FileEntry {
        name,
        content: MappedContent::Mapped(mmap),
      });
    }
  }

  let mut bytes = Vec::with_capacity(len as usize);
  (&file).read_to_end(&mut bytes).ok()?;
  if bytes.contains(&0) {
    return None;
  }
  let content = String::from_utf8(bytes).ok()?;
  Some(FileEntry {
    name,
    content: MappedContent::String(content),
  })
}

/// Load multiple files as FileEntry structs in parallel.
/// Large files are memory mapped, small ones are read.
/// Binary and non-UTF-8 files are skipped.
pub fn load_files(
  paths: Vec<PathBuf>,
) -> Result<Vec<FileEntry>, Box<dyn Error>> {
  Ok(with_io_pool(|| {
    paths
      .par_iter()
      .filter_map(|path| load_file(path))
      .collect()
  }))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::types::MappedContent;
  use std::fs::{self, File};
  use std::io::Write;
  use tempfile::tempdir;

  #[test]
  fn test_merge_file_lines() {
    let file1 = FileEntry {
      name: "file1.txt".to_string(),
      content: MappedContent::String("Line one\nLine Two\n".to_string()),
    };
    let file2 = FileEntry {
      name: "file2.txt".to_string(),
      content: MappedContent::String("Another line\n".to_string()),
    };
    let lines = merge_file_lines(
      &|line: &&str| line.trim().len() > 5,
      vec![file1, file2],
      //
    );
    let expected_lines = vec![
      LineEntry {
        file_name: "file1.txt".to_string(),
        line_number: 1,
        content: "Line one".to_string(),
      },
      LineEntry {
        file_name: "file1.txt".to_string(),
        line_number: 2,
        content: "Line Two".to_string(),
      },
      LineEntry {
        file_name: "file2.txt".to_string(),
        line_number: 1,
        content: "Another line".to_string(),
      },
    ];
    assert_eq!(lines, expected_lines);
  }

  #[test]
  fn test_find_all_files() -> Result<(), Box<dyn Error>> {
    // Create a temporary directory structure
    let temp_dir = tempdir()?;
    let temp_path = temp_dir.path();

    // Create some nested directories
    let subdir = temp_path.join("subdir");
    fs::create_dir(&subdir)?;

    // Create some files
    let file1 = temp_path.join("file1.txt");
    let file2 = subdir.join("file2.txt");

    File::create(&file1)?.write_all(b"Test content 1")?;
    File::create(&file2)?.write_all(b"Test content 2")?;

    // Test the function
    let files = find_all_files(temp_path)?;

    assert_eq!(files.len(), 2);

    // Check that we found all the files
    assert!(files.iter().any(|p| p.ends_with("file1.txt")));
    assert!(files.iter().any(|p| p.ends_with("file2.txt")));

    Ok(())
  }

  #[test]
  fn test_load_files() -> Result<(), Box<dyn Error>> {
    // Create a temporary directory
    let temp_dir = tempdir()?;
    let temp_path = temp_dir.path();

    // Create some files
    let file1 = temp_path.join("file1.txt");
    let file2 = temp_path.join("file2.txt");

    File::create(&file1)?.write_all(b"Test content 1")?;
    File::create(&file2)?.write_all(b"Test content 2")?;

    // Test the function
    let file_entries = load_files(vec![file1.clone(), file2.clone()])?;

    assert_eq!(file_entries.len(), 2);
    assert_eq!(file_entries[0].name, file1.to_string_lossy());
    // Content checks using our PartialEq implementation
    assert!(file_entries[0].content == "Test content 1");
    assert_eq!(file_entries[1].name, file2.to_string_lossy());
    assert!(file_entries[1].content == "Test content 2");

    // Additional check with as_str()
    match &file_entries[0].content {
      MappedContent::Mapped(mmap) => {
        assert_eq!(std::str::from_utf8(mmap).unwrap(), "Test content 1");
      }
      MappedContent::String(s) => {
        assert_eq!(s, "Test content 1");
      }
    }

    Ok(())
  }
}
