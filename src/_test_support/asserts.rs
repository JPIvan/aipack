use crate::support::text::truncate_with_ellipsis;
use std::convert::Into;
use std::fmt::Formatter;

pub fn assert_contains<'a, T>(data: T, val: &str)
where
	T: Into<DataContainer<'a>>,
{
	let container: DataContainer = data.into();
	assert!(container.contains(val), "Should contain: {val}\nBut was: {container:?}");
}

pub fn assert_contains_one_of(actual: &str, expected: &[&str]) {
	assert!(
		expected.iter().any(|value| actual.contains(value)),
		"Should contain at least one of: {expected:?}\nBut was: {actual}"
	);
}

pub fn assert_not_contains<'a, T>(data: T, val: &str)
where
	T: Into<DataContainer<'a>>,
{
	let container: DataContainer = data.into();
	assert!(
		!container.contains(val),
		"Should not contain: {val}\nBut was: {container:?}"
	);
}

pub fn assert_ends_with<'a, T>(data: T, val: &str)
where
	T: Into<DataContainer<'a>>,
{
	let container: DataContainer = data.into();
	assert!(
		container.ends_with(val),
		"Should end with: {val}\nBut was: {container:?}"
	);
}

pub fn assert_not_ends_with<'a, T>(data: T, val: &str)
where
	T: Into<DataContainer<'a>>,
{
	let container: DataContainer = data.into();
	assert!(
		!container.ends_with(val),
		"Should not end with: {val}\nBut was: {container:?}"
	);
}

/// Assert JSON equality. Ignore object key order and whitespace.
#[track_caller]
pub fn assert_json_eq(actual: &str, expected: &str) {
	let actual: serde_json::Value = serde_json::from_str(actual).expect("Invalid actual JSON");
	let expected: serde_json::Value = serde_json::from_str(expected).expect("Invalid expected JSON");
	assert_eq!(actual, expected);
}

// region:    --- Support Types

pub enum DataContainer<'a> {
	Slice(&'a [&'a str]),
	Str(&'a str),
}

impl std::fmt::Debug for DataContainer<'_> {
	fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
		match self {
			DataContainer::Slice(slice) => write!(f, "{slice:?}"),
			DataContainer::Str(s) => {
				let s = truncate_with_ellipsis(s, 64, "...");
				write!(f, "{s}")
			}
		}
	}
}

impl<'a> From<&'a [&'a str]> for DataContainer<'a> {
	fn from(slice: &'a [&'a str]) -> Self {
		DataContainer::Slice(slice)
	}
}

impl<'a> From<&'a Vec<&'a str>> for DataContainer<'a> {
	fn from(vec: &'a Vec<&'a str>) -> Self {
		DataContainer::Slice(&vec[..])
	}
}

impl<'a> From<&'a str> for DataContainer<'a> {
	fn from(string: &'a str) -> Self {
		DataContainer::Str(string)
	}
}

impl<'a> From<&'a String> for DataContainer<'a> {
	fn from(string: &'a String) -> Self {
		DataContainer::Str(string)
	}
}

impl DataContainer<'_> {
	fn contains(&self, val: &str) -> bool {
		match self {
			DataContainer::Slice(slice) => slice.contains(&val),
			DataContainer::Str(string) => string.contains(val),
		}
	}

	fn ends_with(&self, val: &str) -> bool {
		match self {
			DataContainer::Slice(slice) => {
				if let Some(last) = slice.last() {
					last.ends_with(val)
				} else {
					false
				}
			}
			DataContainer::Str(string) => string.ends_with(val),
		}
	}
}

// endregion: --- Support Types

// region:    --- Tests

#[cfg(test)]
mod tests {
	type Result<T> = core::result::Result<T, Box<dyn std::error::Error>>; // For tests.

	use super::*;

	#[test]
	fn test_assert_contains() -> Result<()> {
		let data_vec = vec!["apple", "banana", "cherry"];
		assert_contains(&data_vec, "banana");

		let data_slice: &[&str] = &["dog", "cat", "mouse"];
		assert_contains(data_slice, "cat");

		let data_str = "This is a test string";
		assert_contains(data_str, "test");

		Ok(())
	}

	#[test]
	fn test_assert_contains_one_of() {
		assert_contains_one_of("apple banana", &["apple", "cherry"]);
		assert_contains_one_of("apple banana", &["cherry", "banana"]);
		assert_contains_one_of("apple banana", &["apple", "banana"]);
	}

	#[test]
	#[should_panic(expected = "Should contain at least one of:")]
	fn test_assert_contains_one_of_no_match() {
		assert_contains_one_of("apple banana", &["cherry", "orange"]);
	}

	#[test]
	#[should_panic(expected = "Should contain at least one of:")]
	fn test_assert_contains_one_of_empty_expected() {
		assert_contains_one_of("apple banana", &[]);
	}

	#[test]
	fn test_test_support_asserts_ends_with_simple() -> Result<()> {
		// -- Setup & Fixtures
		let data_vec = vec!["apple", "banana", "cherry"];
		let data_slice: &[&str] = &["dog", "cat", "mouse"];
		let data_str = "This is a test string";

		// -- Exec & Check
		assert_ends_with(&data_vec, "y");
		assert_ends_with(data_slice, "e");
		assert_ends_with(data_str, "string");

		assert_not_ends_with(&data_vec, "x");
		assert_not_ends_with(data_slice, "dog");
		assert_not_ends_with(data_str, "test");

		Ok(())
	}
	#[test]
	fn test_assert_json_eq_equal() {
		let fixtures = [
			// Object key order
			(r#"{"a":1,"b":2}"#, r#"{"b":2,"a":1}"#),
			// Whitespace
			(r#"{"a":1}"#, "{ \t\"a\":  1  \n  }"),
			// Nested objects
			(r#"{"a":[{"b":1,"c" : 2}]}"#, r#"{"a" : [{"c":2,"b":1}]}"#),
		];

		for (actual, expected) in fixtures {
			assert_json_eq(actual, expected);
		}
	}

	#[test]
	fn test_assert_json_eq_not_equal() {
		let fixtures = [
			// Different values
			(r#"{"a":1}"#, r#"{"a":2}"#),
			// Different types
			(r#"{"a":1}"#, r#"{"a":"1"}"#),
			// Different keys
			(r#"{"a":1}"#, r#"{"b":1}"#),
			// Different array order
			(r#"[1,2]"#, r#"[2,1]"#),
		];

		for (actual, expected) in fixtures {
			assert!(
				std::panic::catch_unwind(|| assert_json_eq(actual, expected)).is_err(),
				"Should reject unequal JSON: {actual} != {expected}"
			);
		}
	}

	#[test]
	fn test_assert_json_eq_invalid_json() {
		let fixtures = [("invalid", r#"{"a":1}"#), (r#"{"a":1}"#, "invalid")];

		for (actual, expected) in fixtures {
			assert!(
				std::panic::catch_unwind(|| assert_json_eq(actual, expected)).is_err(),
				"Should reject invalid JSON: {actual}, {expected}"
			);
		}
	}
}

// endregion: --- Tests
