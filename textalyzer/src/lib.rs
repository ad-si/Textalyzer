pub mod duplication;
pub mod file_utils;
pub mod frequency;
pub mod line_length;
pub mod output;
pub mod types;

extern crate colored;
extern crate ignore;
extern crate memmap2;
extern crate pad;
extern crate rayon;
extern crate terminal_size;
extern crate unicode_width;

use colored::Colorize;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::hash::Hash;
use std::io::Write;
use std::path::Path;
use unicode_normalization::{is_nfc, UnicodeNormalization};

use duplication::{find_duplicate_lines, find_multi_line_duplications};
use file_utils::{find_all_files, load_files};
use frequency::{add_word_frequencies, format_freq_map};
use line_length::process_and_output_line_length;
use output::output_duplications;
use types::{Command, Config, FrequencyItem};
use types::{DuplicationItem, DuplicationLocation};

/// Borrow text already in NFC, including ASCII and canonical memory-mapped text.
pub(crate) fn normalize_nfc(text: &str) -> Cow<'_, str> {
  if text.is_ascii() || is_nfc(text) {
    Cow::Borrowed(text)
  } else {
    Cow::Owned(text.nfc().collect())
  }
}

/// Merge two count maps by adding up the counts, reusing the larger map
pub(crate) fn merge_counts<K: Eq + Hash, V: std::ops::AddAssign + Default>(
  a: HashMap<K, V>,
  b: HashMap<K, V>,
) -> HashMap<K, V> {
  let (mut large, small) = if a.len() >= b.len() { (a, b) } else { (b, a) };
  for (key, count) in small {
    *large.entry(key).or_default() += count;
  }
  large
}

pub fn run<A: Write>(
  config: Config,
  mut output_stream: A,
) -> Result<(), Box<dyn Error>> {
  match config.command {
    Command::Histogram {
      paths,
      json,
      case_sensitive,
    } => {
      // Collect all file entries from all specified paths
      let mut all_files = Vec::new();
      let mut scanned_dirs = 0;
      let mut scanned_files = 0;

      // Process each path argument
      for path_str in paths {
        let path = Path::new(&path_str);

        if path.is_file() {
          // Single file
          all_files.push(path.to_path_buf());
          scanned_files += 1;
        } else if path.is_dir() {
          // Directory traversal
          let files = find_all_files(path)?;
          if !json {
            writeln!(
              &mut output_stream,
              "{}",
              format!(
                "🔎 Scanning {} files in directory: {}",
                files.len(),
                path.display()
              )
              .bold()
            )?;
          }

          all_files.extend(files);
          scanned_dirs += 1;
        } else {
          return Err(
            format!("Path does not exist: {}", path.display()).into(),
          );
        }
      }

      if !json && scanned_dirs == 0 && scanned_files > 0 {
        writeln!(
          &mut output_stream,
          "{}",
          format!("🔎 Scanning {} file(s)", all_files.len()).bold()
        )?;
      }

      if all_files.is_empty() {
        return Err("No valid files found in the specified paths".into());
      }

      // Load all collected files
      let file_entries = load_files(all_files)?;

      // Count words per thread and merge the resulting maps
      let combined_freq_map = file_entries
        .par_iter()
        .fold(HashMap::new, |mut freq_map, file_entry| {
          if let Some(content) = file_entry.content.as_str() {
            add_word_frequencies(content, case_sensitive, &mut freq_map);
          }
          freq_map
        })
        .reduce(HashMap::new, merge_counts);

      if json {
        // Convert HashMap to Vec<FrequencyItem> for stable JSON output
        let mut freq_vec: Vec<FrequencyItem> = combined_freq_map
          .into_iter()
          .map(|(word, count)| FrequencyItem { word, count })
          .collect();
        // Sort by count descending, then alphabetically for stability
        freq_vec
          .sort_by(|a, b| b.count.cmp(&a.count).then(a.word.cmp(&b.word)));
        let json_output = serde_json::to_string_pretty(&freq_vec)?;
        writeln!(&mut output_stream, "{json_output}")?;
      } else {
        let formatted = format_freq_map(combined_freq_map);
        // Use instead writeln! of println! to avoid "broken pipe" errors
        writeln!(&mut output_stream, "{formatted}")?;
      }
      Ok(())
    }
    Command::Duplication {
      paths,
      min_lines,
      files_only,
      json,
    } => {
      // Collect all file entries from all specified paths
      let mut all_files = Vec::new();
      let mut scanned_dirs = 0;
      let mut scanned_files = 0;

      // Process each path argument
      for path_str in paths {
        let path = Path::new(&path_str);

        if path.is_file() {
          // Single file
          all_files.push(path.to_path_buf());
          scanned_files += 1;
        } else if path.is_dir() {
          // Directory traversal
          let files = find_all_files(path)?;
          if !json {
            writeln!(
              &mut output_stream,
              "{}",
              format!(
                "🔎 Scanning {} files in directory: {}",
                files.len(),
                path.display()
              )
              .bold()
            )?;
          }

          all_files.extend(files);
          scanned_dirs += 1;
        } else {
          return Err(
            format!("Path does not exist: {}", path.display()).into(),
          );
        }
      }

      let mut seen = HashSet::new();
      all_files.retain(|path| {
        seen.insert(path.canonicalize().unwrap_or_else(|_| path.clone()))
      });

      if !json && scanned_dirs == 0 && scanned_files > 0 {
        writeln!(
          &mut output_stream,
          "{}",
          format!("🔎 Scanning {} file(s)", all_files.len()).bold()
        )?;
      }

      if all_files.is_empty() {
        return Err("No valid files found in the specified paths".into());
      }

      // Load all collected files
      let file_entries = load_files(all_files)?;

      // Choose the appropriate function based on the min_lines value
      let duplications = if min_lines <= 1 {
        // For min_lines of 1, use the single-line detection function
        find_duplicate_lines(file_entries)
      } else {
        // For min_lines > 1, use the multi-line detection
        find_multi_line_duplications(file_entries, min_lines)
      };

      if json {
        let semantic: Vec<DuplicationItem> = duplications
          .into_iter()
          .map(|(content, locs)| DuplicationItem {
            content,
            locations: locs
              .into_iter()
              .map(|(path, line)| DuplicationLocation { path, line })
              .collect(),
          })
          .collect();
        let json_output = serde_json::to_string_pretty(&semantic)?;
        writeln!(&mut output_stream, "{json_output}")?;
        Ok(())
      } else {
        output_duplications(duplications, output_stream, files_only)
      }
    }
    Command::LineLength { paths, json } => {
      // Collect all file entries from all specified paths
      let mut all_files = Vec::new();
      let mut scanned_dirs = 0;
      let mut scanned_files = 0;

      // Process each path argument
      for path_str in paths {
        let path = Path::new(&path_str);

        if path.is_file() {
          // Single file
          all_files.push(path.to_path_buf());
          scanned_files += 1;
        } else if path.is_dir() {
          // Directory traversal
          let files = find_all_files(path)?;
          if !json {
            writeln!(
              &mut output_stream,
              "{}",
              format!(
                "🔎 Scanning {} files in directory: {}",
                files.len(),
                path.display()
              )
              .bold()
            )?;
          }

          all_files.extend(files);
          scanned_dirs += 1;
        } else {
          return Err(
            format!("Path does not exist: {}", path.display()).into(),
          );
        }
      }

      if !json && scanned_dirs == 0 && scanned_files > 0 {
        writeln!(
          &mut output_stream,
          "{}",
          format!("🔎 Scanning {} file(s)", all_files.len()).bold()
        )?;
      }

      if all_files.is_empty() {
        return Err("No valid files found in the specified paths".into());
      }

      // Load all collected files
      let file_entries = load_files(all_files)?;

      // Process and output the line length histogram
      process_and_output_line_length(file_entries, output_stream, json)
    }
  }
}
