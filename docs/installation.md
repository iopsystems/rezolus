# Installation Guide

This guide covers all available methods for installing Rezolus on supported platforms.

## Prerequisites

- **Linux kernel 5.8+** - Required for eBPF-based samplers (CPU, network, block I/O metrics)
- **Root/sudo access** - Required for eBPF programs and system metric collection
- **systemd** - For service management (optional)

## Quick Install (recommended)

The install script will add our repositories and install Rezolus using your
package manager.

**Supported distributions:**
- Debian: 13 (trixie/stable), 12 (bookworm/oldstable)
- Ubuntu: 22.04 (jammy), 24.04 (noble), 26.04 (resolute). 20.04 (focal) was last packaged in 5.22.1.
- Enterprise Linux 9 and 10 (Rocky Linux, AlmaLinux, RHEL, CentOS Stream, Oracle Linux)
- Amazon Linux: 2023

```bash
curl -fsSL https://install.rezolus.com | sudo bash
```

The Linux installer prompts before enabling the Agent and Exporter services.
For unattended installation, append `-s -- -y` to `sudo bash`; add
`--disable-services` to install without starting collection. Hindsight is
disabled by default. See the [quick start](../README.md#quick-start) for a first
recording and the [usage guide](usage.md) for service configuration.

## macOS

For macOS users, install via Homebrew:

```bash
brew install iopsystems/iop/rezolus
```

Local macOS collection provides CPU usage, CPU frequency and CPU and SoC energy
(Apple silicon), memory, network traffic, TCP counters, block-I/O counters,
filesystem space, NVMe drive health and Apple GPU metrics (the TCP counters
need root), not Linux eBPF samplers. The viewer, recorder, and
analysis tools can also work with remote Linux agents or existing recordings.
No systemd services are installed on macOS.

Or build from source following the instructions below.

## Package Repository

If you prefer to add our repositories yourself, you may follow the distribution
specific instructions:

### Debian/Ubuntu

```bash
# Add repository and install
source /etc/os-release
DISTRO=$(echo "$ID" | tr '[:upper:]' '[:lower:]')
CODENAME="$VERSION_CODENAME"
ARCH="$(dpkg --print-architecture)"   # amd64 or arm64
curl -fsSL https://us-apt.pkg.dev/doc/repo-signing-key.gpg | sudo gpg --dearmor -o /etc/apt/trusted.gpg.d/rezolus-archive-keyring.gpg
echo "deb [arch=${ARCH}] https://us-apt.pkg.dev/projects/rezolus ${DISTRO}-${CODENAME} main" | sudo tee /etc/apt/sources.list.d/rezolus.list
sudo apt update && sudo apt install rezolus
```

### Enterprise Linux / Amazon Linux

```bash
# Add repository and install
source /etc/os-release
case "$ID" in
    # One repo per Enterprise Linux major version, shared by all derivatives.
    rocky|almalinux|rhel|centos|ol) REPO_NAME="rocky${VERSION_ID%%.*}" ;;
    amzn) REPO_NAME="al2023" ;;
esac
sudo tee /etc/yum.repos.d/rezolus.repo <<EOF
[rezolus]
name=Rezolus Repository
baseurl=https://us-yum.pkg.dev/projects/rezolus/${REPO_NAME}
enabled=1
gpgcheck=1
gpgkey=https://us-yum.pkg.dev/doc/repo-signing-key.gpg
EOF
sudo dnf install rezolus
```

## Direct Package Download

If you can't add our repository but still wish to use a packaged release, you
may download `.deb` or `.rpm` packages from our [releases page](https://github.com/iopsystems/rezolus/releases/latest)
and install with:

Note: most users will not need the dbgsym packages that contain just debug
symbols.

```bash
# Debian/Ubuntu
sudo dpkg -i rezolus_*.deb

# Enterprise/Amazon Linux  
sudo rpm -i rezolus-*.rpm
```

## Building from Source

If you need to build Rezolus from source, you can either build the binary directly or create distribution packages.

### Build Prerequisites

Building the eBPF programs needs a C toolchain, clang, and libelf:

```bash
# Debian/Ubuntu
sudo apt install -y build-essential pkg-config libelf-dev clang

# Enterprise Linux (Rocky, Alma, RHEL, ...) / Amazon Linux
sudo dnf install -y gcc elfutils-devel clang

# macOS (no Linux eBPF samplers)
xcode-select --install
```

### One-Command Install from Source

To build and install the latest release without cloning:

```bash
cargo install --git https://github.com/iopsystems/rezolus --tag v5.19.0 --locked rezolus
```

Omit `--tag` to build the default branch. This installs the binary to
`~/.cargo/bin/rezolus`; the configs and systemd units below are not installed,
so set those up by hand if you want to run Rezolus as a service.

Note that `cargo install rezolus` (from crates.io) is **not** the way to install
current Rezolus — that registry is stuck on an old version.

### Building the Binary

To build just the Rezolus binary without packaging:

```bash
# Clone the repository
git clone https://github.com/iopsystems/rezolus.git
cd rezolus

# Install Rust if not already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Build the release binary
cargo build --release

# The binary will be at ./target/release/rezolus
./target/release/rezolus --version

# Install system-wide (optional)
sudo cp target/release/rezolus /usr/local/bin/
sudo mkdir -p /etc/rezolus
sudo cp config/*.toml /etc/rezolus/

# Install systemd services (optional)
sudo cp debian/rezolus.rezolus.service /etc/systemd/system/rezolus.service
sudo cp debian/rezolus.rezolus-exporter.service /etc/systemd/system/rezolus-exporter.service
sudo cp debian/rezolus.rezolus-hindsight.service /etc/systemd/system/rezolus-hindsight.service
sudo systemctl daemon-reload

# Enable and start services (optional)
sudo systemctl enable --now rezolus
sudo systemctl enable --now rezolus-exporter
```

## Building Packages from Source

If you need to create distribution packages, you can build them on their respective build hosts.

### Building Debian/Ubuntu Packages

On a Debian or Ubuntu system, you can build `.deb` packages using standard Debian build tools:

```bash
# Clone the repository
git clone https://github.com/iopsystems/rezolus.git
cd rezolus

# Install build dependencies
sudo apt update
sudo apt install -y build-essential dpkg-dev devscripts curl

# Install Rust if not already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Install additional build dependencies from debian/control
sudo apt build-dep -y .

# Build the packages
dpkg-buildpackage -b -us -uc

# Packages will be in the parent directory
ls -la ../*.deb
```

### Building RPM Packages

On an Enterprise Linux (Rocky, Alma, RHEL, ...) or Amazon Linux system, you can build `.rpm` packages:

```bash
# Clone the repository
git clone https://github.com/iopsystems/rezolus.git
cd rezolus

# Install build dependencies
sudo dnf install -y gcc rpm-build jq rsync

# Install Rust if not already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
source "$HOME/.cargo/env"

# Build the release binary
cargo build --release

# Create RPM build environment
mkdir -p ./target/rpmbuild/{BUILD,RPMS,SOURCES,SPECS,SRPMS}

# Prepare the spec file
cp rpm/rezolus.spec.template ./target/rpmbuild/SPECS/rezolus.spec
VERSION=$(cargo metadata --no-deps --format-version 1 | jq -r '.packages[0].version')
sed -i "s/@NAME@/rezolus/g" ./target/rpmbuild/SPECS/rezolus.spec
sed -i "s/@VERSION@/$VERSION/g" ./target/rpmbuild/SPECS/rezolus.spec
sed -i "s/@RELEASE@/1/g" ./target/rpmbuild/SPECS/rezolus.spec
sed -i "s/@ARCH@/$(uname -m)/g" ./target/rpmbuild/SPECS/rezolus.spec

# Copy source files to the build directory (excluding target)
rsync -av --exclude='target/' --exclude='.git/' . ./target/rpmbuild/SOURCES/

# Build the RPM
rpmbuild --define "_topdir $(pwd)/target/rpmbuild" -bb ./target/rpmbuild/SPECS/rezolus.spec

# Packages will be in ./target/rpmbuild/RPMS/
ls -la ./target/rpmbuild/RPMS/*/*.rpm
```

## Post-Installation

### Verify Installation

Check that Rezolus is installed and running:

```bash
# Check version
rezolus --version

# Check service status (if using systemd)
sudo systemctl status rezolus
sudo systemctl status rezolus-exporter

# View metrics (exporter endpoint)
curl http://localhost:4242/metrics
```

### Configuration

Configuration files are located in `/etc/rezolus/`:

- `agent.toml` - Main agent configuration (samplers, intervals)
- `exporter.toml` - Prometheus exporter settings
- `hindsight.toml` - Hindsight service configuration

The packages install each of these as a file that sets nothing, and create an
empty drop-in directory beside each: `agent.d/`, `exporter.d/` and
`hindsight.d/`. The reference configs, with every setting and its default
documented, are installed at `/usr/share/doc/rezolus/examples/`.

Each service reads its main file, then every file in its `.d/` directory whose
name ends in `.toml` and does not start with `.`, in byte-wise order of file
name. Tables merge key by key; a later file's string, number, boolean or array
replaces the earlier value whole. A drop-in that cannot be read, including a
symlink to a missing file, is an error. A parse error names the file and line;
a type error names the key and lists the files read. At log level `info` (the
default) the startup log lists the files read. The packages install no file
in the `.d/` directories, so an upgrade never replaces or prompts over the
files there.

To modify which samplers are enabled or adjust collection intervals, put the
settings in a file of your own, such as `/etc/rezolus/agent.d/50-local.toml`:

```toml
[samplers.cpu_perf]
enabled = false
```

make it readable by the user the service runs as (`rezolus` for the exporter
and hindsight; `sudo chmod 644 FILE`), and restart the service:

```bash
sudo systemctl restart rezolus
```

### Troubleshooting

If services fail to start, check the logs:

```bash
# View service logs
sudo journalctl -u rezolus -n 50
sudo journalctl -u rezolus-exporter -n 50

# Check kernel version (for eBPF support)
uname -r

# Verify eBPF is available
ls /sys/fs/bpf/
```
