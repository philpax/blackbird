//! A track's encoded audio, which can be played while it is being downloaded.
//!
//! The download appends to an [`AudioBuffer`], and the playback thread decodes
//! from it through an `AudioReader`. A reader that catches up with the download
//! waits for it. The audio thread mustn't wait, so it consults a `ReadAhead`
//! first, and plays silence until there is enough to decode.
//!
//! Only formats that can be opened from their beginning alone are played
//! early. The others (e.g. Ogg, whose duration is read from its end) become
//! playable once the download completes.

use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use tokio::sync::Notify;

/// How many bytes must be ready ahead of the decoder for playback to start,
/// or to resume after it caught up with the download. Larger than
/// `STALL_MARGIN`, so that a slow download causes a few longer pauses rather
/// than many short ones.
const START_MARGIN: u64 = 512 * 1024;

/// How few bytes may be left ahead of the decoder before playback waits for
/// the download. More than a decoder reads at once, so that the audio thread
/// never reads audio that hasn't arrived.
#[cfg(feature = "audio")]
const STALL_MARGIN: u64 = 128 * 1024;

/// A track's encoded audio, complete or still being downloaded. Cheap to
/// clone, as the clones share the audio.
#[derive(Clone)]
pub(crate) struct AudioBuffer(Arc<Shared>);

struct Shared {
    contents: Mutex<Contents>,
    /// Signalled whenever `contents` changes.
    changed: Condvar,
    /// The length of the received audio, for the audio thread to read without
    /// contending for the lock.
    received: AtomicU64,
    /// Whether the download has ended, in whichever way, so that no more
    /// audio will arrive. Outside the lock for the same reason.
    ended: AtomicBool,
    cancelled: Notify,
}

struct Contents {
    data: Vec<u8>,
    /// The length of the whole audio, if the server announced it.
    expected_len: Option<u64>,
    /// The layout of the audio, once enough has arrived to tell.
    layout: Option<Layout>,
    progress: Progress,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Downloading,
    Complete,
    Failed,
    /// Nothing wants the audio any more.
    Cancelled,
}

impl AudioBuffer {
    /// An empty buffer for a download to fill.
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            contents: Mutex::new(Contents {
                data: Vec::new(),
                expected_len: None,
                layout: None,
                progress: Progress::Downloading,
            }),
            changed: Condvar::new(),
            received: AtomicU64::new(0),
            ended: AtomicBool::new(false),
            cancelled: Notify::new(),
        }))
    }

    /// Records the length of the whole audio that the server announced, if it
    /// did, and makes room for it.
    pub fn expect_len(&self, len: Option<u64>) {
        let mut contents = self.0.contents.lock().unwrap();
        contents.expected_len = len;
        if let Some(len) = len.and_then(|len| usize::try_from(len).ok()) {
            // Growing the buffer later would copy it while readers wait. This
            // is only an optimisation, so a length there is no room for is
            // left to fail if that much audio really arrives.
            let _ = contents.data.try_reserve_exact(len);
        }
    }

    /// Adds audio that has arrived. Returns whether that made the audio
    /// playable.
    pub fn append(&self, chunk: &[u8]) -> bool {
        let mut contents = self.0.contents.lock().unwrap();
        if contents.progress != Progress::Downloading {
            return false;
        }
        let was_playable = contents.is_playable();
        contents.data.extend_from_slice(chunk);
        if contents.layout.is_none() {
            contents.layout = Layout::detect(&contents.data);
        }
        let became_playable = !was_playable && contents.is_playable();
        self.0
            .received
            .store(contents.data.len() as u64, Ordering::Release);
        drop(contents);
        self.0.changed.notify_all();
        became_playable
    }

    /// Records that all of the audio has arrived.
    pub fn complete(&self) {
        self.end(Progress::Complete);
    }

    /// Records that the download failed. What has arrived can still be read.
    pub fn fail(&self) {
        self.end(Progress::Failed);
    }

    /// Stops the download, unless it has already ended. What has arrived can
    /// still be read.
    pub fn cancel(&self) {
        if self.end(Progress::Cancelled) {
            self.0.cancelled.notify_one();
        }
    }

    /// Returns whether the download hadn't ended already.
    fn end(&self, progress: Progress) -> bool {
        let mut contents = self.0.contents.lock().unwrap();
        if contents.progress != Progress::Downloading {
            return false;
        }
        contents.progress = progress;
        self.0.ended.store(true, Ordering::Release);
        drop(contents);
        self.0.changed.notify_all();
        true
    }

    /// Waits for the download to be cancelled. Only the download itself may
    /// wait for this, as only one waiter is woken.
    pub async fn cancelled(&self) {
        self.0.cancelled.notified().await;
    }

    /// Whether the audio can be decoded from the beginning without waiting
    /// for the download.
    pub fn is_playable(&self) -> bool {
        self.0.contents.lock().unwrap().is_playable()
    }

    pub fn is_complete(&self) -> bool {
        self.0.contents.lock().unwrap().progress == Progress::Complete
    }

    /// Whether the download ended before all of the audio arrived, because it
    /// failed or was cancelled.
    #[cfg(feature = "audio")]
    pub fn is_interrupted(&self) -> bool {
        matches!(
            self.0.contents.lock().unwrap().progress,
            Progress::Failed | Progress::Cancelled
        )
    }

    /// How much audio has arrived, in bytes.
    pub fn received(&self) -> u64 {
        self.0.received.load(Ordering::Acquire)
    }

    /// Whether `other` is a clone of this buffer.
    pub fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Complete audio, as if it had been downloaded.
#[cfg(test)]
impl From<&[u8]> for AudioBuffer {
    fn from(data: &[u8]) -> Self {
        let buffer = Self::new();
        buffer.append(data);
        buffer.complete();
        buffer
    }
}

/// Leaves out the audio, which can be tens of megabytes.
impl std::fmt::Debug for AudioBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let contents = self.0.contents.lock().unwrap();
        f.debug_struct("AudioBuffer")
            .field("received", &contents.data.len())
            .field("expected_len", &contents.expected_len)
            .field("progress", &contents.progress)
            .finish()
    }
}

impl Contents {
    fn is_playable(&self) -> bool {
        match self.progress {
            Progress::Complete => true,
            Progress::Failed | Progress::Cancelled => false,
            Progress::Downloading => {
                // The decoder needs the length to seek, so audio of unknown
                // length isn't played early.
                let (Some(len), Some(Layout::Sequential { audio_start })) =
                    (self.expected_len, self.layout)
                else {
                    return false;
                };
                self.data.len() as u64 >= len.min(audio_start as u64 + START_MARGIN)
            }
        }
    }
}

/// How an audio file is laid out, as far as playing it early is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// The audio follows metadata that ends at `audio_start`, and nothing
    /// after that is needed to start decoding.
    Sequential { audio_start: usize },
    /// Anything else, which may need to be read from its end.
    Opaque,
}

impl Layout {
    /// Detects the layout of the file that starts with `data`, or returns
    /// `None` if more of it is needed. Metadata can hold megabytes of
    /// pictures, so its end is found rather than assumed.
    fn detect(data: &[u8]) -> Option<Self> {
        let mut start = 0;
        loop {
            let header = bytes::<10>(data, start)?;
            if !header.starts_with(b"ID3") {
                break;
            }
            start = start.checked_add(id3v2_len(header))?;
        }
        let header = bytes::<4>(data, start)?;
        let audio_start = match header {
            b"fLaC" => flac_audio_start(data, start + 4)?,
            b"RIFF" if bytes::<12>(data, start)?.ends_with(b"WAVE") => {
                wav_audio_start(data, start + 12)?
            }
            // The sync word of an MPEG audio frame. A zero layer is reserved
            // there, and tells AAC in ADTS frames apart.
            [0xff, second, ..] if second & 0xe0 == 0xe0 && second & 0x06 != 0 => start,
            _ => return Some(Self::Opaque),
        };
        Some(Self::Sequential { audio_start })
    }
}

/// The `N` bytes of `data` at `offset`, if it is long enough.
fn bytes<const N: usize>(data: &[u8], offset: usize) -> Option<&[u8; N]> {
    data.get(offset..)?.first_chunk()
}

/// The length of the ID3v2 tag with this header, including the header.
fn id3v2_len(header: &[u8; 10]) -> usize {
    const HEADER_LEN: usize = 10;
    const HAS_FOOTER: u8 = 0x10;
    // Each byte of the size holds seven bits.
    let size = header[6..]
        .iter()
        .fold(0, |size, byte| size << 7 | usize::from(byte & 0x7f));
    let footer_len = if header[5] & HAS_FOOTER != 0 {
        HEADER_LEN
    } else {
        0
    };
    HEADER_LEN + size + footer_len
}

/// Follows the chain of FLAC metadata blocks at `offset` to its end.
fn flac_audio_start(data: &[u8], mut offset: usize) -> Option<usize> {
    const IS_LAST: u8 = 0x80;
    loop {
        let [kind, len @ ..] = bytes::<4>(data, offset)?;
        let len = u32::from_be_bytes([0, len[0], len[1], len[2]]);
        offset = offset.checked_add(4 + len as usize)?;
        if kind & IS_LAST != 0 {
            return Some(offset);
        }
    }
}

/// Follows the RIFF chunks at `offset` to the contents of the `data` chunk.
fn wav_audio_start(data: &[u8], mut offset: usize) -> Option<usize> {
    const HEADER_LEN: usize = 8;
    loop {
        let [id @ .., l0, l1, l2, l3] = bytes::<HEADER_LEN>(data, offset)?;
        offset = offset.checked_add(HEADER_LEN)?;
        if id == b"data" {
            return Some(offset);
        }
        // Chunks are padded to an even length.
        let len = u32::from_le_bytes([*l0, *l1, *l2, *l3]) as usize;
        offset = offset.checked_add(len)?.checked_add(len % 2)?;
    }
}

#[cfg(feature = "audio")]
mod reader {
    use std::{
        io::{self, Read, Seek, SeekFrom},
        sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        },
    };

    use super::{AudioBuffer, Progress, STALL_MARGIN, START_MARGIN};

    impl AudioBuffer {
        /// A reader of the audio from its beginning, and a view of how far
        /// the download is ahead of it.
        pub fn reader(&self) -> (AudioReader, ReadAhead) {
            let position = Arc::new(AtomicU64::new(0));
            (
                AudioReader {
                    buffer: self.clone(),
                    position: position.clone(),
                },
                ReadAhead {
                    buffer: self.clone(),
                    position,
                    stalled: false,
                },
            )
        }

        /// The length of the whole audio in bytes: the announced one while it
        /// is being downloaded, as only audio with one is read that early.
        pub fn byte_len(&self) -> u64 {
            let contents = self.0.contents.lock().unwrap();
            let received = contents.data.len() as u64;
            match contents.progress {
                Progress::Complete => received,
                _ => contents.expected_len.unwrap_or(received),
            }
        }
    }

    /// Reads an [`AudioBuffer`], waiting for audio that hasn't arrived yet.
    pub(crate) struct AudioReader {
        buffer: AudioBuffer,
        /// Shared with the [`ReadAhead`].
        position: Arc<AtomicU64>,
    }

    impl Read for AudioReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if out.is_empty() {
                return Ok(0);
            }
            let position = self.position.load(Ordering::Relaxed);
            let shared = &self.buffer.0;
            let mut contents = shared.contents.lock().unwrap();
            loop {
                let ready = usize::try_from(position)
                    .ok()
                    .and_then(|position| contents.data.get(position..))
                    .unwrap_or_default();
                if !ready.is_empty() {
                    let len = ready.len().min(out.len());
                    out[..len].copy_from_slice(&ready[..len]);
                    self.position
                        .store(position + len as u64, Ordering::Release);
                    return Ok(len);
                }
                match contents.progress {
                    Progress::Downloading => contents = shared.changed.wait(contents).unwrap(),
                    Progress::Complete => return Ok(0),
                    Progress::Failed => return Err(io::Error::other("the download failed")),
                    Progress::Cancelled => {
                        return Err(io::Error::other("the download was cancelled"));
                    }
                }
            }
        }
    }

    impl Seek for AudioReader {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            let position = match to {
                SeekFrom::Start(position) => Some(position),
                SeekFrom::Current(offset) => self
                    .position
                    .load(Ordering::Relaxed)
                    .checked_add_signed(offset),
                SeekFrom::End(offset) => self.buffer.byte_len().checked_add_signed(offset),
            }
            .ok_or(io::ErrorKind::InvalidInput)?;
            self.position.store(position, Ordering::Release);
            Ok(position)
        }
    }

    /// Tells how far a download is ahead of an [`AudioReader`], without
    /// waiting for either.
    pub(crate) struct ReadAhead {
        buffer: AudioBuffer,
        position: Arc<AtomicU64>,
        /// Whether the reader caught up with the download, and is waiting for
        /// it to get ahead again.
        stalled: bool,
    }

    impl ReadAhead {
        /// Whether the decoder can go on without waiting for the download.
        pub fn is_ready(&mut self) -> bool {
            if self.has_ended() {
                return true;
            }
            let ahead = self
                .buffer
                .received()
                .saturating_sub(self.position.load(Ordering::Acquire));
            let margin = if self.stalled {
                START_MARGIN
            } else {
                STALL_MARGIN
            };
            self.stalled = ahead < margin;
            !self.stalled
        }

        /// Whether the download has ended, so that reading anywhere returns
        /// right away.
        pub fn has_ended(&self) -> bool {
            self.buffer.0.ended.load(Ordering::Acquire)
        }
    }
}
#[cfg(feature = "audio")]
pub(crate) use reader::ReadAhead;

#[cfg(test)]
mod tests {
    use super::*;

    const MARGIN: usize = START_MARGIN as usize;

    /// A FLAC file's beginning: a stream info block and a picture, with
    /// `audio_len` bytes after them. Returns where the audio starts too.
    fn flac(picture_len: usize, audio_len: usize) -> (Vec<u8>, usize) {
        let mut data = b"fLaC\x00\x00\x00\x22".to_vec();
        data.extend([0; 34]);
        data.push(0x80 | 6);
        data.extend(&(picture_len as u32).to_be_bytes()[1..]);
        data.resize(data.len() + picture_len, 0);
        let audio_start = data.len();
        data.resize(audio_start + audio_len, 0);
        (data, audio_start)
    }

    fn sequential(audio_start: usize) -> Option<Layout> {
        Some(Layout::Sequential { audio_start })
    }

    #[test]
    fn the_audio_of_a_flac_starts_after_its_metadata() {
        let (data, audio_start) = flac(100_000, 10);
        assert_eq!(Layout::detect(&data), sequential(audio_start));
        // Not known until the header of the last block has arrived.
        assert_eq!(Layout::detect(&data[..44]), None);
    }

    #[test]
    fn the_audio_after_an_id3_tag_starts_at_the_end_of_the_tag() {
        // A size of 0x101, in seven bits per byte.
        let tag_len = 10 + 0x81;
        let mut mp3 = b"ID3\x04\x00\x00\x00\x00\x01\x01".to_vec();
        mp3.resize(tag_len, 0);
        assert_eq!(Layout::detect(&mp3), None);
        mp3.extend([0xff, 0xfb, 0x90, 0x00, 0, 0, 0, 0, 0, 0]);
        assert_eq!(Layout::detect(&mp3), sequential(tag_len));
    }

    #[test]
    fn the_audio_of_a_wav_starts_at_its_data_chunk() {
        let mut data = b"RIFF\0\0\0\0WAVE".to_vec();
        // An odd length is padded.
        data.extend(b"LIST\x03\0\0\0abc\0");
        data.extend(b"data\0\0\0\0");
        assert_eq!(Layout::detect(&data), sequential(data.len()));
    }

    #[test]
    fn formats_that_may_need_their_end_are_opaque() {
        for header in [
            b"OggS\0\0\0\0\0\0\0\0",
            b"\0\0\0\x20ftypM4A ",
            // AAC in ADTS frames, which shares its sync word with MP3.
            b"\xff\xf1\x50\x80\0\0\0\0\0\0\0\0",
        ] {
            assert_eq!(Layout::detect(header), Some(Layout::Opaque), "{header:?}");
        }
    }

    /// Pictures come before the audio, so a fixed number of bytes from the
    /// start may not hold any.
    #[test]
    fn a_download_is_playable_once_enough_audio_follows_the_metadata() {
        let (data, audio_start) = flac(2 * MARGIN, 2 * MARGIN);
        let buffer = AudioBuffer::new();
        buffer.expect_len(Some(data.len() as u64));

        assert!(!buffer.append(&data[..audio_start + MARGIN - 1]));
        assert!(!buffer.is_playable());
        assert!(buffer.append(&data[audio_start + MARGIN - 1..][..1]));
        assert!(buffer.is_playable());
        // Only reported when it changes.
        assert!(!buffer.append(&data[audio_start + MARGIN..]));
    }

    #[test]
    fn audio_that_cannot_be_played_early_is_playable_once_complete() {
        let (flac, _) = flac(0, 2 * MARGIN);
        let ogg = [b"OggS".as_slice(), &[0; 2 * MARGIN]].concat();
        for (data, announced) in [(&flac, None), (&ogg, Some(ogg.len() as u64))] {
            let buffer = AudioBuffer::new();
            buffer.expect_len(announced);
            assert!(!buffer.append(data));
            assert!(!buffer.is_playable());
            buffer.complete();
            assert!(buffer.is_playable());
        }
    }

    #[test]
    fn a_download_ends_once() {
        let buffer = AudioBuffer::from([1, 2, 3].as_slice());
        buffer.cancel();
        assert!(buffer.is_complete());

        let buffer = AudioBuffer::new();
        buffer.cancel();
        buffer.complete();
        assert!(!buffer.is_complete());
        assert!(!buffer.append(&[1]));
        assert_eq!(buffer.received(), 0);
    }

    #[cfg(feature = "audio")]
    mod reader {
        use std::{
            io::{Read as _, Seek as _, SeekFrom},
            thread,
        };

        use super::*;

        #[test]
        fn a_reader_waits_for_audio_that_has_not_arrived() {
            let buffer = AudioBuffer::new();
            buffer.append(&[1, 2]);
            let (mut reader, _) = buffer.reader();
            let reading = thread::spawn(move || {
                let mut data = vec![];
                reader.read_to_end(&mut data).map(|_| data)
            });
            buffer.append(&[3]);
            buffer.complete();
            assert_eq!(reading.join().unwrap().unwrap(), [1, 2, 3]);
        }

        /// A track that is no longer wanted mustn't hold up the playback
        /// thread.
        #[test]
        fn cancelling_a_download_releases_a_waiting_reader() {
            let buffer = AudioBuffer::new();
            let (mut reader, _) = buffer.reader();
            let reading = thread::spawn(move || reader.read(&mut [0]));
            buffer.cancel();
            assert!(reading.join().unwrap().is_err());
        }

        #[test]
        fn a_stalled_reader_waits_for_a_larger_margin_than_it_stalled_at() {
            let stall_margin = STALL_MARGIN as usize;
            let buffer = AudioBuffer::new();
            let (mut reader, mut read_ahead) = buffer.reader();
            buffer.append(&vec![0; MARGIN]);
            assert!(read_ahead.is_ready());

            reader
                .seek(SeekFrom::Start((MARGIN - stall_margin) as u64))
                .unwrap();
            assert!(read_ahead.is_ready());
            reader.read_exact(&mut [0]).unwrap();
            assert!(!read_ahead.is_ready());

            buffer.append(&vec![0; stall_margin]);
            assert!(!read_ahead.is_ready());
            buffer.append(&vec![0; MARGIN - 2 * stall_margin]);
            assert!(!read_ahead.is_ready());
            buffer.append(&[0]);
            assert!(read_ahead.is_ready());
        }

        /// However little is left, all of it can be played once the download
        /// has ended.
        #[test]
        fn a_reader_never_stalls_once_the_download_has_ended() {
            let buffer = AudioBuffer::new();
            let (_, mut read_ahead) = buffer.reader();
            assert!(!read_ahead.is_ready());
            buffer.fail();
            assert!(read_ahead.is_ready());
        }
    }
}
