pub use filesmate_worker_api::*;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Write a length-prefixed JSON frame asynchronously and flush.
pub async fn write_frame_async<W, T>(writer: &mut W, value: &T) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let frame = encode_frame(value)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a length-prefixed JSON frame asynchronously, checking `MAX_FRAME_BYTES` BEFORE allocating.
pub async fn read_frame_async<R, T>(reader: &mut R) -> Result<T, FrameError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::UnexpectedEof);
        }
        Err(err) => return Err(FrameError::Io(err)),
    }

    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(FrameError::EmptyFrame);
    }
    if len > MAX_FRAME_BYTES {
        return Err(FrameError::FrameTooLarge {
            size: len,
            max: MAX_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    match reader.read_exact(&mut payload).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => {
            return Err(FrameError::UnexpectedEof);
        }
        Err(err) => return Err(FrameError::Io(err)),
    }
    decode_payload(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_protocol_uses_snake_case_and_be_framing() {
        let req = WorkerRequest::Extract {
            request_id: 42,
            path: "/tmp/invoice.pdf".to_string(),
            options: ExtractOptions::default(),
        };
        let frame = encode_frame(&req).expect("encode frame");
        let len = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
        assert_eq!(len, frame.len() - 4);

        let val: serde_json::Value = serde_json::from_slice(&frame[4..]).expect("parse json");
        assert_eq!(val["op"], "extract");
        assert_eq!(val["request_id"], 42);
        assert_eq!(val["options"]["max_text_chars"], DEFAULT_MAX_TEXT_CHARS);
        assert_eq!(val["options"]["max_pdf_pages"], DEFAULT_MAX_PDF_PAGES);

        let mut cursor = io::Cursor::new(frame);
        let decoded: WorkerRequest = read_frame_sync(&mut cursor).expect("decode frame");
        assert_eq!(decoded, req);
    }

    #[test]
    fn oversized_frame_header_rejected_without_reading_body() {
        let oversized_len = (MAX_FRAME_BYTES as u32) + 1;
        let header = oversized_len.to_be_bytes();
        let mut cursor = io::Cursor::new(header.to_vec());
        let err = read_frame_sync::<_, WorkerResponse>(&mut cursor)
            .expect_err("oversized header must fail immediately");
        assert!(matches!(
            err,
            FrameError::FrameTooLarge {
                size,
                max
            } if size == MAX_FRAME_BYTES + 1 && max == MAX_FRAME_BYTES
        ));
    }

    #[test]
    fn zero_length_frame_rejected() {
        let mut cursor = io::Cursor::new(vec![0u8, 0, 0, 0]);
        let err = read_frame_sync::<_, WorkerResponse>(&mut cursor)
            .expect_err("zero-length header must fail");
        assert!(matches!(err, FrameError::EmptyFrame));
    }

    #[test]
    fn extraction_result_default_clone_debug_and_metadata_roundtrip() {
        let mut res = ExtractionResult {
            text: "Invoice #1042".into(),
            mime_ext_mismatch: true,
            ..Default::default()
        };
        res.metadata
            .insert("origin_host".into(), "billing.stripe.com".into());
        res.metadata.insert("title".into(), "Stripe Receipt".into());

        let cloned = res.clone();
        assert_eq!(cloned, res);
        assert!(!format!("{cloned:?}").is_empty());

        let resp = WorkerResponse::Extracted {
            request_id: 7,
            result: Box::new(res),
        };
        let frame = encode_frame(&resp).expect("encode response");
        let val: serde_json::Value = serde_json::from_slice(&frame[4..]).expect("json");
        assert_eq!(val["status"], "extracted");
        assert_eq!(val["result"]["mime_ext_mismatch"], true);
        assert_eq!(
            val["result"]["metadata"]["origin_host"],
            "billing.stripe.com"
        );
    }
}
