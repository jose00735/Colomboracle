//! ID3 tags, so an MP3 still says which video it belongs to even outside the library.

use id3::frame::{Comment, ExtendedText};
use id3::{Tag, TagLike, Version};
use std::path::Path;

use crate::{Error, VideoMeta};

pub const MEDIA_ID_KEY: &str = "COLOMBORACLE_MEDIA_ID";

pub fn write(path: &Path, meta: &VideoMeta) -> Result<(), Error> {
    let mut tag = Tag::new();
    tag.set_title(if meta.video.is_empty() { meta.display_name() } else { meta.video.clone() });
    tag.set_album(meta.course_or_default());
    tag.set_artist("Colomboracle");
    tag.set_genre("Doblaje");
    tag.add_frame(ExtendedText { description: MEDIA_ID_KEY.into(), value: meta.media_id.clone() });
    if !meta.module.is_empty() {
        tag.add_frame(ExtendedText { description: "COLOMBORACLE_MODULE".into(), value: meta.module.clone() });
    }
    if !meta.page_url.is_empty() {
        tag.add_frame(Comment { lang: "spa".into(), description: "Video".into(), text: meta.page_url.clone() });
    }
    tag.write_to_path(path, Version::Id3v24).map_err(|e| Error::Tag(e.to_string()))
}

/// The media id stored in an MP3's tags, if any.
pub fn read_media_id(path: &Path) -> Option<String> {
    let tag = Tag::read_from_path(path).ok()?;
    tag.extended_texts().find(|t| t.description == MEDIA_ID_KEY).map(|t| t.value.clone())
}
