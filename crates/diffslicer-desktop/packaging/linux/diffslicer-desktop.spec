# The diffslicer-desktop .rpm — this file is the package's metadata. The
# release workflow runs rpmbuild against it directly:
#
#   rpmbuild --define "_topdir <throwaway tree>" \
#            --define "diffslicer_version <release tag>" \
#            --define "staged_dir <staged FHS tree>" \
#            -bb diffslicer-desktop.spec
#
# diffslicer_version carries the release tag; staged_dir is the usr tree the
# workflow stages for linuxdeploy (usr/bin/diffslicer-desktop,
# usr/share/applications/diffslicer.desktop, usr/share/icons/hicolor,
# usr/share/licenses/diffslicer/LICENSE).
Name:           diffslicer-desktop
Version:        %{diffslicer_version}
Release:        1%{?dist}
Summary:        Desktop front-end for diffslicer
License:        MIT
URL:            https://github.com/diffslicer/diffslicer

# The linked libraries, mapped to package names. Whatever else the binary
# NEEDs — the bzip2 and xz libraries, glibc — rpm's dependency generator
# picks up from the ELF and the target system's package manager resolves.
# wgpu renders through Vulkan or OpenGL, both dlopened at runtime, so they
# never show up in a link scan: they are suggestions, not requires.
Requires:       git
Requires:       libxcb
Requires:       libxkbcommon
Requires:       libxkbcommon-x11
Suggests:       vulkan-loader
Suggests:       mesa-vulkan-drivers

%description
Desktop front-end for diffslicer — review and refine AI-assisted code changes in
git repositories.

The app groups a git diff into reviewable chunks and drives an LLM over
them, with language-server structural summaries feeding the grouping. It
spawns git itself. Rendering goes through wgpu, which dlopens a Vulkan or
OpenGL driver at runtime — desktop systems ship both.

%install
install -Dm755 %{staged_dir}/usr/bin/diffslicer-desktop \
  %{buildroot}%{_bindir}/diffslicer-desktop
install -Dm644 %{staged_dir}/usr/share/applications/diffslicer.desktop \
  %{buildroot}%{_datadir}/applications/diffslicer.desktop
install -d %{buildroot}%{_datadir}/icons
cp -a %{staged_dir}/usr/share/icons/hicolor \
  %{buildroot}%{_datadir}/icons/
install -Dm644 %{staged_dir}/usr/share/licenses/diffslicer/LICENSE \
  %{buildroot}%{_datadir}/licenses/diffslicer-desktop/LICENSE

%files
%{_bindir}/diffslicer-desktop
%{_datadir}/applications/diffslicer.desktop
%{_datadir}/icons/hicolor
%{_datadir}/licenses/diffslicer-desktop/LICENSE
