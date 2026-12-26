#!/bin/sh
set -eu

# Both PR and release jobs set BINARY_NAME and TARGET.
package="${1:?expected the package basename}"
case "$package" in
    [!a-zA-Z0-9]*|*[!a-zA-Z0-9._+-]*) echo "Invalid package basename" >&2; exit 1 ;;
esac

mkdir -p dist
mkdir "dist/$package"
cp "target/$TARGET/release/$BINARY_NAME" "target/$TARGET/release/cvmfs-status-server" \
    README.md CHANGELOG.md config.json "dist/$package/"
mkdir "dist/$package/docs"
cp docs/*.md "dist/$package/docs/"

cd dist
tar -czf "$package.tar.gz" "$package"
sha256sum "$package.tar.gz" > "$package.tar.gz.sha256"
