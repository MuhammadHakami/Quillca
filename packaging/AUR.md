# Publishing Quillca to the AUR

Everything here is ready to submit. As of **2026-06-14** the AUR has **paused new account
registration** (spam cleanup), so submission is blocked until they reopen — but the package is prepared
so it's a couple of commands when they do.

The files that get submitted are just **`PKGBUILD`** and **`.SRCINFO`** (in this directory). The AUR
repo never contains the source or build output — only those two files.

## Status of this package

- ✅ `PKGBUILD` builds from the GitHub release tarball (`v0.1.0`), default X11-only build.
- ✅ Validated end-to-end with `makepkg`: builds, `check()` runs the tests, packages
  `bin` + `.desktop` + icon + `LICENSE`.
- ✅ `.SRCINFO` regenerated and consistent with the `PKGBUILD`.
- ⏳ `sha256sums` is `SKIP` until the `v0.1.0` tag is pushed to GitHub — see step 1.

## 1. Finalize the checksum (once `v0.1.0` is pushed to GitHub)

The real checksum can only be computed from the live release tarball:

```sh
cd packaging
git push origin v0.1.0          # if not already pushed (makes the tarball live)
updpkgsums                       # replaces sha256sums=('SKIP') with the real hash
makepkg --printsrcinfo > .SRCINFO
```

## 2. Lint + test-build locally

```sh
sudo pacman -S --needed namcap          # one-time
namcap PKGBUILD
makepkg -si                              # builds, installs; then check it launches: quillca --probe
namcap quillca-*.pkg.tar.zst             # lint the built package
```

## 3. One-time AUR setup (when registration reopens)

1. Create an account at https://aur.archlinux.org and add your **public** SSH key to the profile.
   A dedicated key is tidy:
   ```sh
   ssh-keygen -t ed25519 -f ~/.ssh/aur -C "aur"
   # then add to ~/.ssh/config:
   #   Host aur.archlinux.org
   #     IdentityFile ~/.ssh/aur
   #     User aur
   ```

## 4. Submit

```sh
git clone ssh://aur@aur.archlinux.org/quillca.git aur-quillca
cd aur-quillca
cp ../packaging/PKGBUILD ../packaging/.SRCINFO .
git add PKGBUILD .SRCINFO
git commit -m "Initial import: quillca 0.1.0"
git push origin master            # the AUR's default branch is 'master'
```

## Updating for a new release later

```sh
# in this repo: bump pkgver in PKGBUILD, push the new tag, then:
cd packaging && updpkgsums && makepkg --printsrcinfo > .SRCINFO
# copy PKGBUILD + .SRCINFO into the aur-quillca clone, commit, push.
```

## `quillca-git` (optional VCS package)

A bottom-of-`PKGBUILD` comment block describes turning this into a `quillca-git` package that tracks the
latest commit instead of a tagged release.
