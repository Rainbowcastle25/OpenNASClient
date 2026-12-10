use std::{future::Future, io::Cursor};

use imagesize::ImageType;
use opennas_backup::CancellationToken;
use tokio::sync::Mutex;

const CANCELLED: &str = "The preview was cancelled.";
const MAX_PIXELS: u64 = 40_000_000;

#[derive(Default)]
pub struct PreviewRequests {
    current: Mutex<Option<(u64, CancellationToken)>>,
    transfer: Mutex<()>,
}

impl PreviewRequests {
    pub async fn run<T>(
        &self,
        request_id: u64,
        transfer: impl Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        let token = CancellationToken::new();
        {
            let mut current = self.current.lock().await;
            if let Some((latest, previous)) = current.as_ref() {
                if request_id <= *latest {
                    return Err(CANCELLED.into());
                }
                previous.cancel();
            }
            *current = Some((request_id, token.clone()));
        }
        // Wait for the superseded future to drop its response body before
        // starting another GET. Cancelled waiters never poll their transfer.
        let _active = tokio::select! {
            biased;
            () = token.cancelled() => return Err(CANCELLED.into()),
            active = self.transfer.lock() => active,
        };
        tokio::select! {
            biased;
            () = token.cancelled() => Err(CANCELLED.into()),
            result = transfer => result,
        }
    }
}

pub fn preview_image(preview: Vec<u8>, expected: ImageType) -> Result<Vec<u8>, String> {
    let image_type = imagesize::image_type(&preview).map_err(|_| "The image header is invalid.")?;
    if image_type != expected {
        return Err("The file does not match its image format.".into());
    }
    let size = image_type
        .reader_size(&mut Cursor::new(&preview))
        .map_err(|_| "The image header is invalid.")?;
    let pixels = (size.width as u64).saturating_mul(size.height as u64);
    if pixels == 0 {
        return Err("The image header is invalid.".into());
    }
    if pixels > MAX_PIXELS {
        return Err("The preview exceeds 40 megapixels.".into());
    }
    Ok(preview)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{
        future::pending,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn newer_preview_cancels_the_previous_transfer_before_starting() {
        struct Active(Arc<AtomicBool>);
        impl Drop for Active {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }

        let previews = Arc::new(PreviewRequests::default());
        let active = Arc::new(AtomicBool::new(true));
        let (started, wait_for_start) = oneshot::channel();
        let first = tokio::spawn({
            let previews = Arc::clone(&previews);
            let active = Arc::clone(&active);
            async move {
                previews
                    .run(1, async {
                        let _transfer = Active(active);
                        started.send(()).unwrap();
                        pending::<Result<(), String>>().await
                    })
                    .await
            }
        });
        wait_for_start.await.unwrap();
        previews
            .run(2, async {
                assert!(!active.load(Ordering::SeqCst));
                Ok(())
            })
            .await
            .unwrap();
        assert!(first.await.unwrap().is_err());
    }

    #[test]
    fn preview_rejects_a_small_png_with_excessive_dimensions() {
        assert_eq!(
            preview_image(png_header(10_000, 4_001), ImageType::Png).unwrap_err(),
            "The preview exceeds 40 megapixels."
        );
        assert!(preview_image(png_header(u32::MAX, u32::MAX), ImageType::Png).is_err());
    }

    #[test]
    fn preview_returns_original_bytes_for_an_image_at_the_pixel_limit() {
        let bytes = png_header(10_000, 4_000);
        assert_eq!(preview_image(bytes.clone(), ImageType::Png).unwrap(), bytes);
        assert!(preview_image(bytes.clone(), ImageType::Jpeg).is_err());
        assert!(preview_image(bytes[..19].to_vec(), ImageType::Png).is_err());
    }

    #[tokio::test]
    async fn stale_preview_request_never_polls_its_transfer() {
        let previews = PreviewRequests::default();
        previews.run(2, async { Ok(()) }).await.unwrap();
        let result = previews
            .run::<()>(1, async { panic!("stale transfer started") })
            .await;
        assert_eq!(result.unwrap_err(), CANCELLED);
    }

    fn png_header(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes.extend(b"\x08\x02\0\0\0\0\0\0\0");
        bytes
    }
}
