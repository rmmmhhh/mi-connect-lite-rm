//! TCP record framing for the `ExpressChannel` data plane.
//!
//! The sender writes a ten-byte header for each record. Its final four bytes
//! give the big-endian payload length, preceded by six zero bytes.
//! Typical transfers chunk payloads up to 2 MiB per record.

use std::io::{self, Read};

/// Number of bytes before the payload length.
pub const PREFIX_LEN: usize = 6;
/// Number of bytes in a complete record header.
pub const HEADER_LEN: usize = PREFIX_LEN + 4;
/// Local allocation limit per record, above the 2 MiB chunk size.
pub const MAX_RECORD_LEN: usize = 4 * 1024 * 1024;

/// A failure reading an Express data stream.
#[derive(Debug, thiserror::Error)]
pub enum IngressError {
    /// A record header or payload could not be read, including a premature EOF.
    #[error("reading express {part}: {source}")]
    Read {
        /// Which part of the record was being read.
        part: &'static str,
        /// Underlying I/O error.
        source: io::Error,
    },
    /// The length exceeds the local allocation limit.
    #[error("express record length {0} exceeds {MAX_RECORD_LEN} bytes")]
    RecordTooLarge(usize),
}

/// One data record, with its original header and opaque payload.
#[derive(Debug, PartialEq, Eq)]
pub struct Record {
    /// Header as it appeared on the wire.
    pub header: [u8; HEADER_LEN],
    /// Encoded record body.
    pub payload: Vec<u8>,
}

/// Reads complete records from a connection or a reassembled TCP stream.
#[derive(Debug)]
pub struct RecordReader<R> {
    reader: R,
    at_start: bool,
}

impl<R: Read> RecordReader<R> {
    /// Wraps a stream at its first record.
    pub const fn new(reader: R) -> Self {
        Self {
            reader,
            at_start: true,
        }
    }

    /// Reads the next record. A clean EOF, or a connection containing only six
    /// zero bytes, returns `None`. EOF inside a record is an error.
    pub fn next_record(&mut self) -> Result<Option<Record>, IngressError> {
        self.next_record_cancellable(|| false)
    }

    /// Reads the next record while polling `should_stop` on read timeouts.
    ///
    /// Preserves partial header and payload progress across `WouldBlock` and
    /// `TimedOut` retries so a short socket read timeout never corrupts an
    /// in-flight frame. Returns `Ok(None)` if `should_stop()` becomes `true`
    /// while waiting for more data.
    pub fn next_record_cancellable(
        &mut self,
        should_stop: impl Fn() -> bool,
    ) -> Result<Option<Record>, IngressError> {
        let mut header = [0; HEADER_LEN];
        let mut filled = 0;
        while filled < HEADER_LEN {
            match self.reader.read(&mut header[filled..]) {
                Ok(0) if filled == 0 => return Ok(None),
                Ok(0) if self.at_start && filled == PREFIX_LEN && header == [0; HEADER_LEN] => {
                    return Ok(None);
                }
                Ok(0) => {
                    return Err(IngressError::Read {
                        part: "header",
                        source: io::ErrorKind::UnexpectedEof.into(),
                    });
                }
                Ok(read) => filled += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if should_stop() {
                        return Ok(None);
                    }
                }
                Err(source) => {
                    return Err(IngressError::Read {
                        part: "header",
                        source,
                    });
                }
            }
        }

        self.at_start = false;
        let length =
            u32::from_be_bytes(header[6..].try_into().expect("four length bytes")) as usize;
        if length > MAX_RECORD_LEN {
            return Err(IngressError::RecordTooLarge(length));
        }
        let mut payload = vec![0; length];
        let mut received = 0;
        while received < length {
            match self.reader.read(&mut payload[received..]) {
                Ok(0) => {
                    return Err(IngressError::Read {
                        part: "payload",
                        source: io::ErrorKind::UnexpectedEof.into(),
                    });
                }
                Ok(read) => received += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if should_stop() {
                        return Ok(None);
                    }
                }
                Err(source) => {
                    return Err(IngressError::Read {
                        part: "payload",
                        source,
                    });
                }
            }
        }
        Ok(Some(Record { header, payload }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_all_four_records_at_the_offsets_observed_in_the_capture() {
        let lengths = [0x20_0060_u32, 0x20_0060, 0x09_b7a4, 0x60];
        let mut data = Vec::new();
        for length in lengths {
            data.extend_from_slice(&[0; PREFIX_LEN]);
            data.extend_from_slice(&length.to_be_bytes());
            data.resize(data.len() + length as usize, 0xab);
        }

        let mut stream = RecordReader::new(data.as_slice());
        for length in lengths {
            let record = stream.next_record().unwrap().unwrap();
            assert_eq!(record.payload.len(), length as usize);
            assert_eq!(record.payload[0], 0xab);
        }
        assert_eq!(stream.next_record().unwrap(), None);
    }

    #[test]
    fn only_a_six_byte_zero_stub_is_accepted_as_an_empty_connection() {
        assert_eq!(RecordReader::new(&[0; 6][..]).next_record().unwrap(), None);
        for truncated in [&[1, 0, 0, 0, 0, 0][..], &[0; 7], &[0; 9]] {
            assert!(matches!(
                RecordReader::new(truncated).next_record(),
                Err(IngressError::Read { part: "header", .. })
            ));
        }
    }

    #[test]
    fn cancellable_read_preserves_partial_frame_across_timeouts() {
        struct FlakyReader<'a> {
            chunks: &'a [Result<&'a [u8], io::ErrorKind>],
            index: usize,
        }

        impl Read for FlakyReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let Some(step) = self.chunks.get(self.index) else {
                    return Ok(0);
                };
                self.index += 1;
                match step {
                    Ok(bytes) => {
                        let count = buf.len().min(bytes.len());
                        buf[..count].copy_from_slice(&bytes[..count]);
                        Ok(count)
                    }
                    Err(kind) => Err(io::Error::from(*kind)),
                }
            }
        }

        let steps = [
            Ok(&[0, 0, 0, 0, 0][..]),
            Err(io::ErrorKind::TimedOut),
            Ok(&[0, 0, 0, 0, 4][..]),
            Ok(&[0xde, 0xad][..]),
            Err(io::ErrorKind::WouldBlock),
            Ok(&[0xbe, 0xef][..]),
        ];
        let mut reader = RecordReader::new(FlakyReader {
            chunks: &steps,
            index: 0,
        });
        let record = reader
            .next_record_cancellable(|| false)
            .unwrap()
            .expect("frame");
        assert_eq!(record.payload, vec![0xde, 0xad, 0xbe, 0xef]);

        let stop_steps = [Ok(&[0, 0, 0][..]), Err(io::ErrorKind::TimedOut)];
        let mut stopping = RecordReader::new(FlakyReader {
            chunks: &stop_steps,
            index: 0,
        });
        assert_eq!(stopping.next_record_cancellable(|| true).unwrap(), None);
    }

    #[test]
    fn rejects_oversized_and_truncated_payloads() {
        assert!(matches!(
            RecordReader::new(&[0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff][..]).next_record(),
            Err(IngressError::RecordTooLarge(_))
        ));
        assert!(matches!(
            RecordReader::new(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1][..]).next_record(),
            Err(IngressError::Read {
                part: "payload",
                ..
            })
        ));
    }
}
