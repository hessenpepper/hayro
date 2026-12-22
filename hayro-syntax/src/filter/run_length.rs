use crate::reader::Reader;
use alloc::vec;
use alloc::vec::Vec;

pub(crate) fn decode(data: &[u8]) -> Option<Vec<u8>> {
    decode_checked(data).map(|(decoded, _)| decoded)
}

/// What [`decode`] gives, and whether that is all of it: the data decodes up to its
/// end mark.
pub(crate) fn decode_checked(data: &[u8]) -> Option<(Vec<u8>, bool)> {
    let mut reader = Reader::new(data);
    let mut decoded = vec![];

    loop {
        let length = reader.read_byte()?;

        match length {
            128 => return Some((decoded, true)),
            0..=127 => {
                // PDFBOX-3990, just abort early if stream is invalid.
                let Some(bytes) = reader.read_bytes(length as usize + 1) else {
                    return Some((decoded, false));
                };

                decoded.extend(bytes);
            }
            _ => {
                let length = 257 - length as usize;
                let byte = reader.read_byte()?;
                decoded.reserve(length);
                decoded.resize(decoded.len() + length, byte);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::filter::run_length::decode;

    #[test]
    fn run_length() {
        let input = vec![4, 10, 11, 12, 13, 14, 253, 3, 128];
        assert_eq!(
            decode(&input).unwrap(),
            vec![10, 11, 12, 13, 14, 3, 3, 3, 3]
        );
    }

    #[test]
    fn consecutive_maximum_runs() {
        let output = decode(&[129, 3, 129, 4, 128]).unwrap();
        assert_eq!(output, [[3; 128], [4; 128]].concat());
    }
}
