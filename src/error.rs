use std::error::Error;
use std::fmt;
use std::io;

use wrpl::recording::PacketProvenance;

/// Why a recording could not be processed, and where. There is no partial
/// report. The displayed text names parts and packets, never paths or replay
/// content. The debug output and `cause` can hold bytes of the input.
#[derive(Debug)]
#[non_exhaustive]
pub struct RecordingError {
    pub cause: wrpl::Error,
    /// The part being read. `None` when the failure concerns no single part.
    pub part: Option<u16>,
    /// The last packet read before the failure. It can be in an earlier part.
    pub last_packet: Option<PacketProvenance>,
}

impl RecordingError {
    /// Whether the data ended before a recorded length, as in a file that was
    /// cut off. A damaged length in a complete file looks the same.
    pub fn is_truncated(&self) -> bool {
        match &self.cause {
            wrpl::Error::BadLayout(what) => BEYOND_END.contains(what),
            wrpl::Error::Truncated { .. }
            | wrpl::Error::TruncatedPacket { .. }
            | wrpl::Error::BlkTruncated { .. } => true,
            wrpl::Error::Io(error) => origin(error).kind() == io::ErrorKind::UnexpectedEof,
            _ => false,
        }
    }
}

/// The parser's texts for a section that the file is too short for.
const BEYOND_END: [&str; 2] = [
    "settings BLK extends past end of file",
    "results offset outside packet stream bounds",
];

/// The read error behind a decompression error. The zstd decoder wraps it in
/// its own errors.
fn origin(error: &io::Error) -> &io::Error {
    let mut inner = error.get_ref().map(|e| e as &(dyn Error + 'static));
    while let Some(cause) = inner {
        if let Some(cause) = cause.downcast_ref::<io::Error>() {
            return origin(cause);
        }
        inner = cause.source();
    }
    error
}

impl From<wrpl::Error> for RecordingError {
    fn from(cause: wrpl::Error) -> Self {
        Self {
            cause,
            part: None,
            last_packet: None,
        }
    }
}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(part) = self.part {
            write!(f, "part {part}: ")?;
        }
        // Some parser errors carry input bytes or nested error text.
        match &self.cause {
            wrpl::Error::Io(_) if self.is_truncated() => write!(f, "compressed data ends early"),
            wrpl::Error::Io(error) => match origin(error) {
                error if error.raw_os_error().is_some() => {
                    write!(f, "I/O error: {}", error.kind())
                }
                _ => write!(f, "compressed data is damaged"),
            },
            wrpl::Error::BadFileId(_) => write!(f, "not a WRPL file"),
            wrpl::Error::BlkUnsupportedFormat(_) => write!(f, "unsupported BLK format"),
            wrpl::Error::BlkUnknownParamType { offset, .. } => {
                write!(f, "BLK parameter at offset {offset} has an unknown type")
            }
            wrpl::Error::UnknownCompression(_) => write!(f, "unknown packet stream compression"),
            wrpl::Error::InvalidSizePrefix { offset, .. } => {
                write!(f, "invalid packet size prefix at offset {offset}")
            }
            wrpl::Error::GroundDeltaBaseMissing { .. } => {
                write!(f, "ground sync delta base unavailable")
            }
            wrpl::Error::UnsupportedLayout(what) => write!(f, "unsupported {what}"),
            cause => write!(f, "{cause}"),
        }?;
        if self.is_truncated() {
            write!(f, ", the file may be cut off")?;
        }
        if let Some(last) = &self.last_packet {
            write!(
                f,
                " (last packet read: part {} packet {} at {} ms)",
                last.part_number, last.packet_index_in_part, last.time_ms
            )?;
        }
        Ok(())
    }
}

/// Has no source, because the displayed text already covers `cause`.
impl Error for RecordingError {}
