# Changelog

## 2026-12-27 - v0.6.1

- Normalize text to Unicode NFC before analysis, so that composed and
    decomposed spellings of the same text are treated as equal.
- Scan each file only once when the specified paths overlap.
- Subcommand `histogram`:
  - Keep combining marks and zero-width (non-)joiners inside words.
- Subcommand `duplication`:
  - Apply the minimum length of duplicate lines to characters
      instead of bytes.
- Subcommands `duplication` and `line-length`:
  - Fix invalid `--json` output by not printing progress messages.


## 2026-12-18 - v0.6.0

- Subcommand `histogram`:
  - Add support for multiple paths.
  - Add `--case-sensitive` flag.
  - Fix crash and excessive padding when the text contains very long words.
- Subcommand `duplication`:
  - Speed up multi-line duplication detection by several orders of magnitude.
  - Detect duplications that start with an indented line.
  - Report remaining parts of duplications that partially overlap
      a longer duplication.
  - Make the output order deterministic.
  - Speed up single-line duplication detection (`--min-lines=1`).
- Speed up all subcommands by walking directories in parallel,
    reading small files instead of memory-mapping them,
    processing files in parallel, and buffering the output.
- Library: `find_multi_line_duplications` takes a `min_lines` argument.
- Update all dependencies.


## 2025-07-07 - v0.5.0

- Add support for `--json` flag to `duplication` command


## 2025-06-16 - v0.4.0

- Add new subcommand `line-length` to generate a histogram of line lengths
- Ignore leading and trailing whitespace when checking line duplication
- Use `flake.nix` for dependency management
- Automatically deploy latest version to GitHub Pages


## 2025-03-11 - v0.3.0

- Add support for compiling to WASM and include a webapp build
    to analyze text in the browser.
- Subcommand `duplication`:
  - Implement finding multi-line duplications.
  - Check all nested files when a directory is specified.
  - Allow specifying multiple paths in duplicates check.
  - Improve formatting and color scheme of output.
  - Ignore files specified in common ignore files.
  - Add `--files-only` flag to only show files with duplicates
      and not the duplicated code itself.
  - Add `--min-lines` flag to filter out duplications with less
      than a specified number of lines.
