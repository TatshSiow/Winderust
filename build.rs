fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=locales");
    println!("cargo:rerun-if-changed=resources/winderust.ico");

    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        let version = env!("CARGO_PKG_VERSION");
        let [major, minor, patch] = [
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            env!("CARGO_PKG_VERSION_PATCH"),
        ]
        .map(|part| {
            part.parse::<u16>()
                .expect("Windows VERSIONINFO requires each package version component to fit in u16")
        });
        let file_version = format!("{major},{minor},{patch},0");
        let icon = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR")
                .expect("Cargo must set CARGO_MANIFEST_DIR for build scripts"),
        )
        .join("resources")
        .join("winderust.ico")
        .to_string_lossy()
        .replace('\\', "\\\\");
        let rc = std::path::PathBuf::from(
            std::env::var_os("OUT_DIR").expect("Cargo must set OUT_DIR for build scripts"),
        )
        .join("winderust.rc");

        std::fs::write(
            &rc,
            format!(
                r#"1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {file_version}
PRODUCTVERSION {file_version}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "Tatsh Siow\0"
            VALUE "FileDescription", "Winderust - Windows Performance & Power Manager\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "InternalName", "winderust\0"
            VALUE "OriginalFilename", "winderust.exe\0"
            VALUE "ProductName", "Winderust\0"
            VALUE "ProductVersion", "{version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
            ),
        )
        .map_err(|error| {
            format!(
                "Could not write Windows resources to {}. {error}",
                rc.display()
            )
        })?;

        embed_resource::compile(&rc, embed_resource::NONE)
            .manifest_optional()
            .map_err(|error| format!("Could not embed Windows resources. {error}"))?;
    }
    Ok(())
}
