# AUR package

`PKGBUILD`, `rsdraw.install` and `.SRCINFO` here are the source of truth for the
[`rsdraw`](https://aur.archlinux.org/packages/rsdraw) AUR package. The AUR repository
holds copies of these three files only.

pacman installs every runtime dependency (`gtk4`, `gtk4-layer-shell`, `grim`, and
the libraries GTK uses); the fonts and default config are compiled into the binary.
The one requirement a package cannot provide is a compositor with wlr-layer-shell
(Hyprland, Sway, river, niri, KDE Plasma; not GNOME).

## One-time setup

1. Create an account at <https://aur.archlinux.org/register>.
2. Create an SSH key for the AUR and add its public half under *My Account → SSH Public Key*:
   ```bash
   ssh-keygen -t ed25519 -f ~/.ssh/aur -C aur
   cat ~/.ssh/aur.pub
   ```
3. Tell SSH to use it, in `~/.ssh/config`:
   ```
   Host aur.archlinux.org
     IdentityFile ~/.ssh/aur
     User aur
   ```
4. Put your name and email on the `# Maintainer:` line of `PKGBUILD`.

## Releasing a version

```bash
# 1. In the rsdraw repository: set the version in Cargo.toml (both crates)
#    and pkgver in PKGBUILD (reset pkgrel=1), commit, tag and push.
git tag v0.1.0 && git push origin main v0.1.0

# 2. Fill in the real checksum of the GitHub tag tarball and regenerate .SRCINFO.
cd packaging/aur
updpkgsums                       # from pacman-contrib
makepkg --printsrcinfo > .SRCINFO

# 3. Test a clean build and install (namcap: sudo pacman -S namcap).
makepkg -sfci
namcap PKGBUILD *.pkg.tar.zst
git -C ../.. commit -am "aur: rsdraw 0.1.0-1"   # keep the checksum in the repo too

# 4. Publish. The first push creates the package on the AUR.
git clone ssh://aur@aur.archlinux.org/rsdraw.git ~/aur/rsdraw
cp PKGBUILD rsdraw.install .SRCINFO ~/aur/rsdraw/
cd ~/aur/rsdraw
git add PKGBUILD rsdraw.install .SRCINFO
git commit -m "rsdraw 0.1.0-1"
git push
```

Packaging-only changes (dependencies, install script) bump `pkgrel` instead of `pkgver`.
Always regenerate `.SRCINFO` before pushing; the AUR rejects pushes where it is stale.
