# Installer for Windows

`packaging/windows/build.sh OUTPUT_DIR` builds `JSSDB-Setup-VERSION-COMMIT.exe` on Linux. Nothing is published yet, and the file is not signed. [Making a new version](releasing.md) uses the same script.

## What it does

- Installs for the current user, without administrator rights: the program to `%LOCALAPPDATA%\Programs\JSSDB\bin`, and that folder into the user's `Path`. [AICA](platform.md#developing-with-aica) finds `jssdb` there after a restart.
- Offers an example project, `%USERPROFILE%\JSSDB-Beispiel`, with made-up data (`packaging/windows/beispiel`). If the folder exists, nothing in it is touched. It is not in `Documents`, because OneDrive often synchronizes that folder, which does not go well with a database.
- Adds a guide in German to the start menu, with sentences to try in AICA and the sums that must come out. A test compares them with the program.
- Runs `jssdb version` at the end and says so if the program does not start.
- Uninstalling removes the program and its entry in `Path`. Projects and databases stay, the example too.

`jssdb version` tells which commit a program was built from, and `changed` if there were changes that were not committed. The installer shows the same.

## Building it

Needed: Rust with the target `x86_64-pc-windows-gnu`, the packages `clang lld llvm gcc-mingw-w64-x86-64 mingw-w64-x86-64-dev python3 wine wine32:i386` of Ubuntu 24.04, and [Inno Setup](https://jrsoftware.org/isinfo.php) 6.7.1 installed in Wine. Wine needs a display (Xvfb will do), and that of Ubuntu crashes unless `XDG_RUNTIME_DIR` is set.

- **Built with mingw-w64, not with Visual Studio.** It can be built without Windows, and it needs no Visual C++ runtime on the other computer. But the automatic checks and all measurements use the Visual Studio build, so this one is less tested, and its speed was never compared.
- **Linked with lld, not with GNU ld.** The version of Ubuntu 24.04 (2.41) writes 32-bit relocations for the offsets of thread-local variables.
  Windows loads a program to another address on every start and shifts them, so the first installer crashed at once. Wine does not move programs and hid it. `verschieben.py` refuses such
  relocations and moves the program as Windows does; `build.sh` then runs the moved one with the example.
- **License notices** of all crates in the program are collected by `lizenzen.py`, which fails if a crate has none. Data of others that are compiled into the program have theirs in `packaging/lizenzen`.

## Trying it on a real Windows

The check "Windows setup" (`.github/workflows/windows-setup.yml`) runs for every pull request that is not only documentation, on main, and by hand under "Actions". In one job on a Windows runner of GitHub it

- builds the setup with `build.sh` in Ubuntu 24.04 (WSL), so with the same linker and libraries as the file that is handed out,
- installs it silently over an older version whose program does not start, and checks that the example project stays as it was,
- starts the program from several places in memory,
- opens a database that the first version handed out (873244d9b1) has written (`packaging/windows/altes-projekt`): report and plan values are as before, also after
  the change to the [new format](storage-design.md#compressed-table-files), and the old state is kept,
- signs the stand-in with a certificate made for the test, to try [the place for signing](releasing.md#signing),
- uninstalls it and checks that `Path` is as before and the example with its database is still there (`packaging/windows/test-setup.ps1`).

Then it installs the previous version from its release, loads the example, and updates it to the new one. As long as nothing is published, a setup of the commit behind the draft of 0.2.0 (0860ae45fe) stands for it. The windows of the setup, SmartScreen and Smart App Control are not covered. The job uploads nothing. The file to hand out comes from the workflow [New version](releasing.md#the-button), which does the same steps.
A silent setup ends with code 100 if the program does not start.
