use crate::normalize_nfc;
use crate::types::FileEntry;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

fn normalized_contents(files: &[FileEntry]) -> Vec<Cow<'_, str>> {
  files
    .par_iter()
    .map(|file| normalize_nfc(file.content.as_str().unwrap_or_default()))
    .collect()
}

/// Find single-line duplications in a given text.
/// Works with both memory mapped files and regular string content.
/// Only includes lines with more than 5 characters after trimming.
/// Lines are compared without leading and trailing whitespace.
/// Sorted by line length, longest first.
pub fn find_duplicate_lines(
  files: Vec<FileEntry>,
) -> Vec<(String, Vec<(String, u32)>)> {
  let hash =
    |line: &str| BuildHasherDefault::<DefaultHasher>::default().hash_one(line);

  // (hash, trimmed line, file index, line number)
  let contents = normalized_contents(&files);
  let mut lines: Vec<(u64, &str, u32, u32)> = contents
    .par_iter()
    .enumerate()
    .flat_map_iter(|(file_idx, content)| {
      content
        .lines()
        .enumerate()
        .filter_map(move |(line_idx, line)| {
          let trimmed = line.trim();
          trimmed.chars().nth(5).is_some().then(|| {
            (hash(trimmed), trimmed, file_idx as u32, line_idx as u32 + 1)
          })
        })
    })
    .collect();

  // Sorting by hash first makes most comparisons cheap.
  // Equal lines end up next to each other, ordered by location.
  lines.par_sort_unstable();

  let mut duplications: Vec<(String, Vec<(String, u32)>)> = lines
    .par_chunk_by(|a, b| a.0 == b.0 && a.1 == b.1)
    .filter(|group| group.len() > 1)
    .map(|group| {
      let locations = group
        .iter()
        .map(|&(_, _, file_idx, line_num)| {
          (files[file_idx as usize].name.clone(), line_num)
        })
        .collect();
      (group[0].1.to_string(), locations)
    })
    .collect();

  duplications.par_sort_unstable_by(|a, b| {
    b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0))
  });

  duplications
}

/// Location of a line: (file index, 0-based line index)
type Pos = (u32, u32);

/// Find duplications across files, utilizing parallel processing.
///
/// This function detects sequences of consecutive lines that are duplicated
/// across files or within the same file, prioritizing longer sequences.
/// Lines are compared without leading and trailing whitespace.
/// Only blocks with at least `min_lines` non-empty lines are reported.
/// Empty lines are not counted when determining the line count.
/// When duplications overlap, only the longest one is kept.
///
/// Algorithm:
/// 1. Every trimmed line is interned to an integer id (0 = empty line).
/// 2. Every non-empty start position is keyed by the id sequence up to
///    its `min_lines`-th non-empty line. Only positions sharing a key
///    can start a qualifying duplication.
/// 3. Within a key group, only left-maximal pairs are compared
///    (pairs whose preceding lines differ), because every other pair
///    is contained in a longer duplication.
/// 4. Overlapping duplications are resolved greedily, longest first.
/// 5. Claimed lines are masked and steps 2-4 repeat until nothing new
///    is found, so remainders of partially overlapped duplications
///    are reported as well.
pub fn find_multi_line_duplications(
  files: Vec<FileEntry>,
  min_lines: usize,
) -> Vec<(String, Vec<(String, u32)>)> {
  let min_lines = min_lines.max(1);

  let contents = normalized_contents(&files);
  let file_lines: Vec<Vec<&str>> = contents
    .par_iter()
    .map(|content| content.lines().collect())
    .collect();

  // Intern trimmed lines. Id 0 is reserved for empty lines.
  let mut interner: HashMap<&str, u32> = HashMap::new();
  let file_ids: Vec<Vec<u32>> = file_lines
    .iter()
    .map(|lines| {
      lines
        .iter()
        .map(|line| {
          let trimmed = line.trim();
          if trimmed.is_empty() {
            0
          } else {
            let next_id = interner.len() as u32 + 1;
            *interner.entry(trimmed).or_insert(next_id)
          }
        })
        .collect()
    })
    .collect();
  let interned_count = interner.len() as u32;
  drop(interner);

  let non_empty_prefix = non_empty_prefix_sums(&file_ids);

  // Lines already claimed by a reported duplication
  let mut used: Vec<Vec<bool>> =
    file_ids.iter().map(|ids| vec![false; ids.len()]).collect();
  // Ids used for masking claimed lines, so they never match again
  let mut next_unique_id = interned_count + 1;
  let mut ids = file_ids;
  let mut result = Vec::new();

  // A duplication can lose against an overlapping longer one at some of
  // its locations, while its remaining part is still duplicated elsewhere.
  // Therefore claimed lines are masked and the detection is repeated
  // until no further duplications are found.
  loop {
    let blocks = find_blocks(&ids, min_lines);

    // Render block content and gather sort keys
    let mut blocks: Vec<RenderedBlock> = blocks
      .into_par_iter()
      .map(|(positions, len)| {
        let (file, start) = positions[0];
        let (file, start) = (file as usize, start as usize);
        let end = start + len as usize;
        let prefix = &non_empty_prefix[file];
        let non_empty = (prefix[end] - prefix[start]) as usize;
        let content = dedent(&file_lines[file][start..end]);
        (non_empty, content, positions, len)
      })
      .collect();

    // Most non-empty lines first, then longest content.
    // Ties are broken by location for deterministic output.
    blocks.par_sort_unstable_by(sort_order);

    // Greedily keep the longest duplications and drop overlapping ones
    let found_before = result.len();
    for (non_empty, content, positions, len) in blocks {
      let valid: Vec<Pos> = positions
        .into_iter()
        .filter(|&(file, start)| {
          let range = start as usize..(start + len) as usize;
          !used[file as usize][range].iter().any(|&u| u)
        })
        .collect();

      if valid.len() >= 2 {
        for &(file, start) in &valid {
          let range = start as usize..(start + len) as usize;
          used[file as usize][range.clone()].fill(true);
          for id in &mut ids[file as usize][range] {
            *id = next_unique_id;
            next_unique_id += 1;
          }
        }
        result.push((non_empty, content, valid, len));
      }
    }

    if result.len() == found_before {
      break;
    }
  }

  result.sort_unstable_by(sort_order);
  result
    .into_iter()
    .map(|(_, content, positions, _)| {
      let locations = positions
        .into_iter()
        .map(|(file, start)| (files[file as usize].name.clone(), start + 1))
        .collect();
      (content, locations)
    })
    .collect()
}

type RenderedBlock = (usize, String, Vec<Pos>, u32);

/// Most non-empty lines first, then longest content, then by location
fn sort_order(a: &RenderedBlock, b: &RenderedBlock) -> std::cmp::Ordering {
  b.0
    .cmp(&a.0)
    .then_with(|| b.1.len().cmp(&a.1.len()))
    .then_with(|| a.2.cmp(&b.2))
}

/// Prefix sums of non-empty lines (id != 0) per file for O(1) counting
fn non_empty_prefix_sums(file_ids: &[Vec<u32>]) -> Vec<Vec<u32>> {
  file_ids
    .iter()
    .map(|ids| {
      let mut acc = 0;
      std::iter::once(0)
        .chain(ids.iter().map(|&id| {
          acc += (id != 0) as u32;
          acc
        }))
        .collect()
    })
    .collect()
}

/// Find all left- and right-maximal duplicated line sequences
/// with at least `min_lines` non-empty lines.
/// Returns (sorted start positions, length in lines) per block.
fn find_blocks(
  file_ids: &[Vec<u32>],
  min_lines: usize,
) -> Vec<(Vec<Pos>, u32)> {
  let non_empty_prefix = non_empty_prefix_sums(file_ids);
  // Group start positions by the id sequence spanning `min_lines`
  // non-empty lines
  let mut groups: HashMap<&[u32], Vec<Pos>> = HashMap::new();
  for (file_idx, ids) in file_ids.iter().enumerate() {
    let prefix = &non_empty_prefix[file_idx];
    // Index of the line after the n-th non-empty line (n = prefix value)
    let mut ends: Vec<usize> = Vec::new();
    for (i, &id) in ids.iter().enumerate() {
      if id != 0 {
        ends.push(i + 1);
      }
    }
    for (start, &id) in ids.iter().enumerate() {
      if id == 0 {
        continue;
      }
      let first = prefix[start] as usize; // non-empty lines before start
      if let Some(&end) = ends.get(first + min_lines - 1) {
        groups
          .entry(&ids[start..end])
          .or_default()
          .push((file_idx as u32, start as u32));
      }
    }
  }

  // Context preceding a position: (number of directly preceding empty
  // lines, id of the non-empty line before them).
  // None if the start of the file is reached.
  let left_context = |(file, start): Pos| -> Option<(u32, u32)> {
    let ids = &file_ids[file as usize];
    let mut empty = 0;
    for i in (0..start as usize).rev() {
      if ids[i] == 0 {
        empty += 1;
      } else {
        return Some((empty, ids[i]));
      }
    }
    None
  };

  // Find duplicated blocks: (start positions, length in lines)
  groups
    .into_par_iter()
    .filter(|(_, positions)| positions.len() > 1)
    .flat_map_iter(|(key, mut positions)| {
      let floor = key.len() as u32;
      let found =
        maximal_matches(&mut positions, floor, file_ids, &left_context);

      // Group positions by block content (identical id sequences)
      let mut by_block: HashMap<&[u32], (Vec<Pos>, u32)> = HashMap::new();
      for ((file, start), len) in found {
        let ids = &file_ids[file as usize];
        let key = &ids[start as usize..(start + len) as usize];
        let entry = by_block.entry(key).or_insert_with(|| (Vec::new(), len));
        entry.0.push((file, start));
      }
      by_block.into_values().map(|(mut positions, len)| {
        positions.sort_unstable();
        (positions, len)
      })
    })
    .collect()
}

/// Length of the common line sequence starting at two positions
fn match_len(file_ids: &[Vec<u32>], (fa, pa): Pos, (fb, pb): Pos) -> u32 {
  let a = &file_ids[fa as usize][pa as usize..];
  let b = &file_ids[fb as usize][pb as usize..];
  a.iter().zip(b).take_while(|(x, y)| x == y).count() as u32
}

/// For positions sharing a common prefix of `floor` lines, find every
/// (position, length) for which a left-maximal duplication exists:
/// another position with a different left context whose common
/// line sequence has exactly this length.
///
/// Positions are sorted by the line sequence starting at them.
/// The match length of two positions is then the minimum of the match
/// lengths of all neighbors between them (answered via a sparse table).
/// Walking away from a position, this minimum only decreases, so the walk
/// stops as soon as it reaches `floor`.
fn maximal_matches(
  positions: &mut [Pos],
  floor: u32,
  file_ids: &[Vec<u32>],
  left_context: &dyn Fn(Pos) -> Option<(u32, u32)>,
) -> HashSet<(Pos, u32)> {
  let mut found = HashSet::new();
  let suffix = |(f, s): Pos| &file_ids[f as usize][s as usize..];
  positions.sort_unstable_by(|&a, &b| suffix(a).cmp(suffix(b)));

  // Pairs with the same left context can be extended to the left,
  // so their duplication is part of a longer one.
  // Positions at the start of a file get a unique partition.
  let mut ctx_ids: HashMap<(u32, u32), u32> = HashMap::new();
  let part: Vec<u32> = positions
    .iter()
    .enumerate()
    .map(|(i, &pos)| match left_context(pos) {
      Some(ctx) => {
        let next = ctx_ids.len() as u32;
        *ctx_ids.entry(ctx).or_insert(next)
      }
      None => u32::MAX - i as u32,
    })
    .collect();
  if part.iter().all(|&p| p == part[0]) {
    return found;
  }

  let n = positions.len();
  // Sparse table over match lengths of neighbors
  let mut table: Vec<Vec<u32>> = vec![positions
    .windows(2)
    .map(|w| match_len(file_ids, w[0], w[1]))
    .collect()];
  let mut width = 1;
  while 2 * width < n {
    let prev = table.last().unwrap();
    let row = (0..prev.len() - width)
      .map(|i| prev[i].min(prev[i + width]))
      .collect();
    table.push(row);
    width *= 2;
  }
  // Match length of positions[a] and positions[b] with a < b
  let lcp = |a: usize, b: usize| -> u32 {
    let level = (usize::BITS - 1 - (b - a).leading_zeros()) as usize;
    table[level][a].min(table[level][b - (1 << level)])
  };

  // Nearest index to the left / right with a different partition
  let mut prev_diff: Vec<Option<usize>> = vec![None; n];
  for i in 1..n {
    prev_diff[i] = if part[i - 1] != part[i] {
      Some(i - 1)
    } else {
      prev_diff[i - 1]
    };
  }
  let mut next_diff: Vec<Option<usize>> = vec![None; n];
  for i in (0..n - 1).rev() {
    next_diff[i] = if part[i + 1] != part[i] {
      Some(i + 1)
    } else {
      next_diff[i + 1]
    };
  }

  for i in 0..n {
    let mut last = None;
    let mut j = prev_diff[i];
    while let Some(jj) = j {
      let len = lcp(jj, i);
      if last != Some(len) {
        found.insert((positions[i], len));
        last = Some(len);
      }
      if len == floor || jj == 0 {
        break;
      }
      j = if part[jj - 1] != part[i] {
        Some(jj - 1)
      } else {
        prev_diff[jj - 1]
      };
    }

    let mut j = next_diff[i];
    while let Some(jj) = j {
      let len = lcp(i, jj);
      if last != Some(len) {
        found.insert((positions[i], len));
        last = Some(len);
      }
      if len == floor || jj == n - 1 {
        break;
      }
      j = if part[jj + 1] != part[i] {
        Some(jj + 1)
      } else {
        next_diff[jj + 1]
      };
    }
  }

  found
}

/// Join lines while removing their common leading whitespace.
/// Whitespace-only lines become empty.
fn dedent(lines: &[&str]) -> String {
  let min_indent = lines
    .iter()
    .filter(|l| !l.trim().is_empty())
    .map(|l| l.len() - l.trim_start().len())
    .min()
    .unwrap_or(0);

  lines
    .iter()
    .map(|l| {
      if l.trim().is_empty() {
        ""
      } else {
        l.get(min_indent..).unwrap_or_else(|| l.trim_start())
      }
    })
    .collect::<Vec<&str>>()
    .join("\n")
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::types::{FileEntry, MappedContent};
  use std::fs::File;
  use std::io::Write;
  use std::time::Instant;
  use tempfile::tempdir;

  #[test]
  fn duplication_matches_canonically_equivalent_lines() {
    let files = || {
      vec![FileEntry {
        name: "sample.txt".to_string(),
        content: MappedContent::String(
          "Café number one\nSecond café\n\nCafe\u{301} number one\nSecond cafe\u{301}\n"
            .to_string(),
        ),
      }]
    };
    let locations =
      vec![("sample.txt".to_string(), 1), ("sample.txt".to_string(), 4)];
    let single_lines = find_duplicate_lines(files());
    assert!(single_lines
      .contains(&("Café number one".to_string(), locations.clone())));
    assert_eq!(
      find_multi_line_duplications(files(), 2),
      vec![("Café number one\nSecond café".to_string(), locations)]
    );
  }

  #[test]
  fn test_find_duplicate_lines() {
    let file1 = FileEntry {
      name: "file1.txt".to_string(),
      content: MappedContent::String(
        "\
              This is a test.\n\
              This is only a test.\n\
              This is a test.\n\
              # Ignore empty lines\n\
              \n\
              \n\
              # Ignore short lines\n\
              abc\n\
              abc\n"
          .to_string(),
      ),
    };
    let file2 = FileEntry {
      name: "file2.txt".to_string(),
      content: MappedContent::String("This is a test.\n".to_string()),
    };
    let duplications = find_duplicate_lines(vec![file1, file2]);
    let expected_duplications = vec![(
      "This is a test.".to_string(),
      vec![
        ("file1.txt".to_string(), 1),
        ("file1.txt".to_string(), 3),
        ("file2.txt".to_string(), 1),
      ],
    )];

    assert_eq!(duplications, expected_duplications);
  }

  #[test]
  fn test_find_multi_line_duplications() {
    let file1 = FileEntry {
      name: "file1.txt".to_string(),
      content: MappedContent::String(
        "\
              This is a test.\n\
              This is a second line.\n\
              This is a third line.\n\
              Some other content.\n\
              And another line here.\n\
              This is a test.\n\
              This is a second line.\n\
              A different third line.\n"
          .to_string(),
      ),
    };
    let file2 = FileEntry {
      name: "file2.txt".to_string(),
      content: MappedContent::String(
        "\
              Something unrelated.\n\
              This is a test.\n\
              This is a second line.\n\
              This is a third line.\n\
              Final line.\n"
          .to_string(),
      ),
    };

    let files = vec![file1, file2];
    let duplications = find_multi_line_duplications(files, 1);

    // With overlap handling, we should only have the 3-line duplication
    // because it's longer than the 2-line duplication and they overlap
    assert_eq!(duplications.len(), 1, "Expected exactly 1 duplication");

    // Look for the 3-line duplication
    let three_line_dup =
      "This is a test.\nThis is a second line.\nThis is a third line.";

    // The only duplication should be the 3-line one
    let (block, locations) = &duplications[0];
    assert_eq!(block, three_line_dup, "Expected 3-line duplication");
    assert_eq!(
      locations.len(),
      2,
      "Expected 2 locations for 3-line duplication"
    );
    assert!(locations.contains(&("file1.txt".to_string(), 1)));
    assert!(locations.contains(&("file2.txt".to_string(), 2)));

    // The 2-line duplication should not be present because it's covered
    // by the 3-line duplication at the same starting positions
  }

  #[test]
  fn test_multi_line_duplications_with_non_overlapping() {
    let file1 = FileEntry {
      name: "file1.txt".to_string(),
      content: MappedContent::String(
        "\
              Block A line 1.\n\
              Block A line 2.\n\
              Block A line 3.\n\
              Some middle content.\n\
              Block B line 1.\n\
              Block B line 2.\n"
          .to_string(),
      ),
    };
    let file2 = FileEntry {
      name: "file2.txt".to_string(),
      content: MappedContent::String(
        "\
              Different stuff.\n\
              Block A line 1.\n\
              Block A line 2.\n\
              Block A line 3.\n\
              Some other content.\n\
              Block B line 1.\n\
              Block B line 2.\n"
          .to_string(),
      ),
    };

    let files = vec![file1, file2];
    let duplications = find_multi_line_duplications(files, 1);

    // We should have both duplications since they don't overlap
    assert_eq!(duplications.len(), 2, "Expected exactly 2 duplications");

    let block_a = "Block A line 1.\nBlock A line 2.\nBlock A line 3.";
    let block_b = "Block B line 1.\nBlock B line 2.";

    let mut found_block_a = false;
    let mut found_block_b = false;

    for (block, locations) in &duplications {
      if block == block_a {
        found_block_a = true;
        assert_eq!(locations.len(), 2);
        assert!(locations.contains(&("file1.txt".to_string(), 1)));
        assert!(locations.contains(&("file2.txt".to_string(), 2)));
      } else if block == block_b {
        found_block_b = true;
        assert_eq!(locations.len(), 2);
        assert!(locations.contains(&("file1.txt".to_string(), 5)));
        assert!(locations.contains(&("file2.txt".to_string(), 6)));
      }
    }

    assert!(found_block_a, "Did not find Block A duplication");
    assert!(found_block_b, "Did not find Block B duplication");
  }

  #[test]
  #[ignore] // This is a benchmark test, run it explicitly
  fn benchmark_multi_line_duplications() {
    // Create temporary files with duplications
    let temp_dir = tempdir().unwrap();
    let temp_path = temp_dir.path();

    const NUM_FILES: usize = 20;
    const LINES_PER_FILE: usize = 2000;
    const DUPLICATED_BLOCKS: usize = 30;
    const BLOCK_SIZE: usize = 5;

    let mut files = Vec::new();

    // Generate test files with duplicated blocks
    for i in 0..NUM_FILES {
      let file_path = temp_path.join(format!("file{}.txt", i));
      let mut content = String::new();

      for j in 0..LINES_PER_FILE {
        // Insert duplicated blocks at regular intervals
        if j % 50 == 0 && j < DUPLICATED_BLOCKS * 50 {
          let block_id = j / 50;
          for k in 0..BLOCK_SIZE {
            content.push_str(&format!(
              "This is duplicated block {} line {}\n",
              block_id, k
            ));
          }
        } else {
          content.push_str(&format!("Unique line {} in file {}\n", j, i));
        }
      }

      File::create(&file_path)
        .unwrap()
        .write_all(content.as_bytes())
        .unwrap();
      files.push(file_path);
    }

    // Load files - now using memory mapping
    let file_entries = crate::file_utils::load_files(files).unwrap();

    // Measure performance
    let start = Instant::now();
    let duplications = find_multi_line_duplications(file_entries, 3);
    let duration = start.elapsed();

    println!("Time elapsed: {:?}", duration);
    println!("Found {} duplications", duplications.len());

    // Verify that we found all duplicated blocks
    assert_eq!(duplications.len(), DUPLICATED_BLOCKS);
  }

  #[test]
  fn test_duplication_ignores_indentation() {
    let file1 = FileEntry {
      name: "file1.txt".into(),
      content: MappedContent::String(
        "    fn main() {\n        println!(\"Hello\");\n    }\n".into(),
      ),
    };
    let file2 = FileEntry {
      name: "file2.txt".into(),
      content: MappedContent::String(
        "fn main() {\nprintln!(\"Hello\");\n}\n".into(),
      ),
    };

    // Detect duplicates (multi-line)
    let dups = find_multi_line_duplications(vec![file1, file2], 1);

    // Expect exactly one 3-line duplication independent of indentation
    assert_eq!(dups.len(), 1);
    let (block, locs) = &dups[0];
    assert_eq!(
      block, "fn main() {\n    println!(\"Hello\");\n}",
      "Common indentation of the first location should be removed"
    );
    assert_eq!(locs.len(), 2, "Both files should be reported");
  }

  fn entry(name: &str, content: &str) -> FileEntry {
    FileEntry {
      name: name.into(),
      content: MappedContent::String(content.into()),
    }
  }

  #[test]
  fn test_duplication_starting_with_indented_line() {
    let file1 = entry(
      "file1.txt",
      "fn a() {\n    let x = compute();\n    let y = x + 1;\n    print(y);\n}\n",
    );
    let file2 = entry(
      "file2.txt",
      "fn b() {\n    let x = compute();\n    let y = x + 1;\n    print(y);\n}\n",
    );

    let dups = find_multi_line_duplications(vec![file1, file2], 3);

    assert_eq!(
      dups,
      vec![(
        "    let x = compute();\n    let y = x + 1;\n    print(y);\n}".into(),
        vec![("file1.txt".into(), 2), ("file2.txt".into(), 2)],
      )]
    );
  }

  #[test]
  fn test_remainder_of_partially_overlapped_duplication() {
    // "k c1 c2 c3 c4" is duplicated in file1 and file2,
    // but in file1 its first line belongs to the longer "x1 … x5 k" block
    let file1 = entry("file1.txt", "x1\nx2\nx3\nx4\nx5\nk\nc1\nc2\nc3\nc4\n");
    let file2 = entry("file2.txt", "y\nk\nc1\nc2\nc3\nc4\n");
    let file3 = entry("file3.txt", "x1\nx2\nx3\nx4\nx5\nk\nz\n");

    let dups = find_multi_line_duplications(vec![file1, file2, file3], 3);

    assert_eq!(
      dups,
      vec![
        (
          "x1\nx2\nx3\nx4\nx5\nk".into(),
          vec![("file1.txt".into(), 1), ("file3.txt".into(), 1)],
        ),
        (
          "c1\nc2\nc3\nc4".into(),
          vec![("file1.txt".into(), 7), ("file2.txt".into(), 3)],
        ),
      ]
    );
  }

  #[test]
  fn find_duplicate_lines_counts_characters_not_bytes() {
    let files = vec![FileEntry {
      name: "sample.txt".to_string(),
      content: MappedContent::String(
        "äöüäö\näöüäö\näöüäöü\näöüäöü\n".to_string(),
      ),
    }];
    assert_eq!(
      find_duplicate_lines(files),
      vec![(
        "äöüäöü".to_string(),
        vec![("sample.txt".to_string(), 3), ("sample.txt".to_string(), 4)]
      )]
    );
  }
}
