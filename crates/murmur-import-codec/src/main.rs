//! No UI, permissions, file paths, ASR, database, network, or persistent data.
fn main() {
    #[cfg(target_os = "macos")]
    {
        std::process::exit(murmur_import_codec::helper_entry());
    }
    #[cfg(not(target_os = "macos"))]
    std::process::exit(1);
}
