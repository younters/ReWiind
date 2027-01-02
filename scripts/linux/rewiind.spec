Name: rewiind
Version: %{rw_version}
Release: %{rw_revision}
Summary: GameCube and Wii recompiler
License: MIT
URL: https://github.com/younters/ReWiind
# rpmbuild adds the shared libraries and the glibc version that the program itself names.
Requires: /usr/bin/curl, ca-certificates, SDL3 >= 3.2.10, xdg-utils, vulkan-loader, librsvg2, hicolor-icon-theme
Recommends: bluez
# On ARM64 ReWiind compiles and links games itself. Clang only takes the rare function that it can't.
%ifarch aarch64
Recommends: clang, lld
%else
Requires: clang, lld
%endif

# The binary and non-native resources are already staged and checked.
%global _build_id_links none
%global debug_package %{nil}
%global __os_install_post %{nil}
%description
ReWiind recompiles games from your own GameCube and Wii disc images.

%install
mkdir -p "%{buildroot}"
cp -R "%{_topdir}/stage/usr" "%{buildroot}/"

%files
/usr/bin/rewiind
/usr/share/rewiind
/usr/lib/udev/rules.d/70-rewiind-wii-remote.rules
/usr/share/applications/io.github.younters.ReWiind.desktop
/usr/share/icons/hicolor/scalable/apps/io.github.younters.ReWiind.svg
/usr/share/icons/hicolor/1024x1024/apps/io.github.younters.ReWiind.png
%license /usr/share/licenses/rewiind
