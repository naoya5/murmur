//! Read only the identity of the one macOS application package selected by the user.
//! Never launch it, load its executable, or enumerate installed applications.

use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use murmur_core::settings::valid_profile_bundle_id;
use objc2_foundation::{
    NSData, NSDictionary, NSPropertyListReadOptions, NSPropertyListSerialization, NSString,
};

const MAX_PLIST_BYTES: u64 = 2 * 1024 * 1024;

/// The system picker may resolve a Finder alias before returning its target. After that boundary
/// neither the selected package nor anything inside it may redirect the metadata read. Resolve
/// only its *parent*, so ordinary locations under macOS aliases such as /tmp remain usable.
pub fn selected_bundle_id(path: &Path) -> Option<String> {
    if !path.is_absolute() || !path.extension()?.eq_ignore_ascii_case("app") {
        return None;
    }
    let plist = path
        .parent()?
        .canonicalize()
        .ok()?
        .join(path.file_name()?)
        .join("Contents/Info.plist");
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(plist)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_PLIST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_PLIST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_PLIST_BYTES {
        return None;
    }
    // SAFETY: no format out-pointer is requested. Foundation accepts both XML and binary plists;
    // every returned object, including dictionary values, is type-checked before use.
    let object = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(
            &NSData::with_bytes(&bytes),
            NSPropertyListReadOptions::Immutable,
            std::ptr::null_mut(),
        )
        .ok()?
    };
    let dict = object.downcast_ref::<NSDictionary>()?;
    // CFBundlePackageType is optional. Apple derives its default from the extension,
    // already constrained to .app here. An explicit wrong type is not an application.
    if let Some(kind) = dict.objectForKey(&NSString::from_str("CFBundlePackageType"))
        && kind.downcast_ref::<NSString>()?.to_string() != "APPL"
    {
        return None;
    }
    let value = dict.objectForKey(&NSString::from_str("CFBundleIdentifier"))?;
    let id = value.downcast_ref::<NSString>()?.to_string();
    valid_profile_bundle_id(&id).then_some(id)
}
