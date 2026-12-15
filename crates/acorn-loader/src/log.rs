//! logs to stderr and `acorn.log`, since Phoenix usually starts without a terminal.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

static FILE: OnceLock<File> = OnceLock::new();

pub fn open(home: &Path) {
	if std::fs::create_dir_all(home).is_ok()
		&& let Ok(file) = File::create(home.join("acorn.log"))
	{
		let _ = FILE.set(file);
	}
}

pub fn write(source: &str, message: &str) {
	let line = format!("[{source}] {message}\n");
	let _ = std::io::stderr().write_all(line.as_bytes());
	if let Some(mut file) = FILE.get() {
		let _ = file.write_all(line.as_bytes());
	}
}

#[macro_export]
macro_rules! log {
	($($arg:tt)*) => { $crate::log::write("acorn", &format!($($arg)*)) };
}
