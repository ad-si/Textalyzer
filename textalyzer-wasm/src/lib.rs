use wasm_bindgen::prelude::*;

use textalyzer::{
  duplication::find_multi_line_duplications,
  frequency::{format_freq_map, generate_frequency_map},
  types::FileEntry,
  types::MappedContent,
};

#[wasm_bindgen]
pub fn get_freq_map(text: String) -> String {
  let freq_map = generate_frequency_map(&text, false);
  format_freq_map(freq_map)
}

#[wasm_bindgen]
pub fn get_dup_lines(text: String) -> String {
  let temp_file = FileEntry {
    name: "textarea".to_string(),
    content: MappedContent::String(text),
  };
  let duplications = find_multi_line_duplications(vec![temp_file], 1);
  serde_json::to_string(&duplications).unwrap()
}
