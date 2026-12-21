Rosemary for Linux, using the system's libraries
================================================

This download bundles SDL3 and nothing else. Rosemary uses the libraries that
your distribution provides for everything else. Install them first.

Debian 13, Ubuntu 24.04 or newer:

    sudo apt install libcurl4t64 zlib1g libxkbcommon0 libvulkan1 \
        mesa-vulkan-drivers libwebkitgtk-6.0-4 glib-networking

Arch Linux:

    sudo pacman -S curl zlib libxkbcommon vulkan-icd-loader \
        webkitgtk-6.0 glib-networking

Rosemary starts without the Vulkan and WebKitGTK packages. Vulkan is needed
for Metal, together with a Vulkan driver for your GPU. WebKitGTK 6.0 and
glib-networking are needed for web views. The WebKitGTK package installs the
helpers it needs, such as bubblewrap.

To install: extract this directory anywhere and run bin/rosemary inside it,
or link it into a directory on your PATH:

    ln -s "$PWD/Rosemary/bin/rosemary" ~/.local/bin/rosemary

Keep bin and lib together. Rosemary loads SDL3 from lib/libSDL3.so.0, and
looks for a system copy if you delete that file.

If your distribution is missing a library, use the AppImage instead. It
bundles all of them.
