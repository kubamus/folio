fn main() {
    // GPUI Fast delegates the manifest to its host. The Windows loader needs
    // Common Controls v6 for TaskDialogIndirect, including in the UI test binary.
    #[cfg(windows)]
    {
        println!("cargo::rerun-if-changed=windows/folio.rc");
        println!("cargo::rerun-if-changed=windows/folio.manifest");
        embed_resource::compile_for_everything(
            "windows/folio.rc",
            embed_resource::ParamsIncludeDirs(["windows"]),
        )
        .manifest_required()
        .expect("embed Folio's Windows manifest");
    }
}
