# macOS

The daemon uses the system Bonjour DNS-SD API and IOKit for scanner discovery. SANE
stays in the per-device child process, just as it does on Linux. If IOKit cannot be
started, device discovery falls back to probing the SANE device list every 30 seconds.
Address changes are detected by polling `getifaddrs`; `access.conf` rules using
`local on` are evaluated against the current interface addresses.

## Build and install

### Install from a GitHub release archive

Download and extract `airsand_<version>_macos_arm64.tar.gz`, then run these commands
from the extracted directory:

```sh
brew install sane-backends
sudo install -d -m 755 /usr/local/bin /etc/airsane \
  /usr/local/share/airsand-ui /var/db/airsand/scans
sudo install -m 755 airsand /usr/local/bin/airsand
sudo cp -R ui/. /usr/local/share/airsand-ui/
sudo chown -R root:wheel /usr/local/share/airsand-ui /var/db/airsand
sudo install -m 644 org.airsand.daemon.plist \
  /Library/LaunchDaemons/org.airsand.daemon.plist
sudo chown root:wheel /Library/LaunchDaemons/org.airsand.daemon.plist
sudo launchctl bootstrap system /Library/LaunchDaemons/org.airsand.daemon.plist
```

The release archive targets Apple Silicon (`arm64`). Intel Macs should build from
source using the instructions below.

### Build from source

Install SANE and build the binary and optional front end on the Mac:

```sh
brew install sane-backends
cargo build --release
./scripts/ui.sh
```

Install the binary and UI to the paths used by the launchd plist:

```sh
sudo install -d -m 755 /usr/local/bin /etc/airsane \
  /usr/local/share/airsand-ui /var/db/airsand/scans
sudo install -m 755 target/release/airsand /usr/local/bin/airsand
sudo cp -R ui/dist/. /usr/local/share/airsand-ui/
sudo chown -R root:wheel /usr/local/share/airsand-ui /var/db/airsand
```

The daemon reads its three rules files from `/etc/airsane` by default. Create
`options.conf`, `ignore.conf`, and `access.conf` there as needed. In particular,
review `access.conf` before exposing the scanner to an untrusted network: an empty
file permits every client. The launchd example disables OCR by default; remove
`--ocr=false` and set `--tesseract` to the installed Tesseract path to enable it.

Install and start the system daemon:

```sh
sudo install -m 644 packaging/macos/org.airsand.daemon.plist \
  /Library/LaunchDaemons/org.airsand.daemon.plist
sudo chown root:wheel /Library/LaunchDaemons/org.airsand.daemon.plist
sudo launchctl bootstrap system /Library/LaunchDaemons/org.airsand.daemon.plist
```

The launch daemon runs as root so SANE backends can access USB scanners. Check
`launchctl print system/org.airsand.daemon` and `/var/log/airsand.log`. To stop it:

```sh
sudo launchctl bootout system/org.airsand.daemon
```

The plist uses `/usr/local/bin` for the daemon on both Apple Silicon and Intel Macs;
this is an installation path, not Homebrew's prefix. Homebrew SANE libraries are
searched under both `/opt/homebrew` and `/usr/local`.
