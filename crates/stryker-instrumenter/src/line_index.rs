use stryker_api::{Location, Position};

/// Fast byte-offset <-> 0-based (line, column) index.
#[derive(Debug, Clone)]
pub struct LineIndex {
    line_starts: Vec<usize>,
}

impl LineIndex {
    pub fn new(source: &str) -> Self {
        let mut line_starts = vec![0];
        let bytes = source.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => {
                    line_starts.push(i + 1);
                    i += 1;
                }
                b'\r' => {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                        line_starts.push(i + 2);
                        i += 2;
                    } else {
                        line_starts.push(i + 1);
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }
        Self { line_starts }
    }

    /// Returns 0-based `(line, column)` for a UTF-8 byte offset.
    /// Column is measured in UTF-16 code units (matching JS/Babel column semantics).
    pub fn position(&self, source: &str, byte_offset: usize) -> Position {
        let clamped = byte_offset.min(source.len());
        let line = match self.line_starts.binary_search(&clamped) {
            Ok(idx) => idx,
            Err(idx) => idx.saturating_sub(1),
        };
        let line_start = self.line_starts[line];
        let slice = &source[line_start..clamped];
        let column = if slice.is_ascii() {
            slice.len()
        } else {
            slice.encode_utf16().count()
        };
        Position { line, column }
    }

    pub fn location(&self, source: &str, start: usize, end: usize) -> Location {
        Location {
            start: self.position(source, start),
            end: self.position(source, end),
        }
    }

    pub fn location_with_offset(
        &self,
        source: &str,
        start: usize,
        end: usize,
        offset: Position,
    ) -> Location {
        let loc = self.location(source, start, end);
        Location {
            start: Position {
                line: loc.start.line + offset.line,
                column: loc.start.column + if loc.start.line == 0 { offset.column } else { 0 },
            },
            end: Position {
                line: loc.end.line + offset.line,
                column: loc.end.column + if loc.end.line == 0 { offset.column } else { 0 },
            },
        }
    }
}
