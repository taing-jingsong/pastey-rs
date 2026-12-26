//! Reads the words in saved images, on this Mac, so that they can be searched.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};

use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSArray, NSData, NSDictionary};
use objc2_vision::{VNImageRequestHandler, VNRecognizeTextRequest, VNRequestTextRecognitionLevel};

use crate::store::{Result, Store};

/// Starts a background thread with its own connection to the database in `dir`. It reads all
/// images not read yet, now and whenever something is sent.
pub fn start(dir: PathBuf) -> Sender<()> {
    let (wake, woken) = channel();
    std::thread::spawn(move || {
        let mut store = match Store::open(&dir) {
            Ok(store) => store,
            Err(e) => return eprintln!("pastey: image search is off: {e}"),
        };
        loop {
            if let Err(e) = read_all(&mut store) {
                eprintln!("pastey: could not read an image: {e}");
            }
            if woken.recv().is_err() {
                return;
            }
        }
    });
    wake
}

fn read_all(store: &mut Store) -> Result<()> {
    for (id, path) in store.unread_images()? {
        // An unreadable image counts as one without words, or it would be tried forever.
        store.set_image_text(id, &recognize(&path).unwrap_or_default())?;
    }
    Ok(())
}

/// The lines of text in an image, top to bottom.
fn recognize(path: &Path) -> Option<String> {
    let data = std::fs::read(path).ok()?;
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setAutomaticallyDetectsLanguage(true);
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &NSData::with_bytes(&data),
            &NSDictionary::new(),
        );
        handler
            .performRequests_error(&NSArray::from_slice(&[&***request]))
            .ok()?;
        let lines: Vec<String> = request
            .results()?
            .iter()
            .filter_map(|line| Some(line.topCandidates(1).firstObject()?.string().to_string()))
            .collect();
        Some(lines.join("\n"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_words_and_survives_broken_files() {
        let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/words.png");
        assert_eq!(
            recognize(&sample).as_deref(),
            Some("Invoice 2041\nTotal due")
        );
        assert_eq!(recognize(Path::new("/bin/ls")), None);
        assert_eq!(recognize(Path::new("/gone.png")), None);
    }
}
