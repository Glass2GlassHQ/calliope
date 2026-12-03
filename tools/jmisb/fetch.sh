#!/usr/bin/env bash
# Downloads jmisb and its runtime deps from Maven Central, checks each against
# its published sha1, builds jmisb's EGM96 geoid module (unreleased, so it comes
# from a pinned GitHub commit checked by sha256), and prints the
# CALLIOPE_JMISB_CLASSPATH export line.
set -euo pipefail
dir=${CALLIOPE_JMISB_DIR:-$HOME/.cache/calliope/jmisb}
central=https://repo1.maven.org/maven2
jars=(
  org/jmisb/jmisb-api/1.12.0/jmisb-api-1.12.0.jar
  org/jmisb/jmisb-core-common/1.12.0/jmisb-core-common-1.12.0.jar
  org/slf4j/slf4j-api/1.7.32/slf4j-api-1.7.32.jar
  org/slf4j/slf4j-nop/1.7.32/slf4j-nop-1.7.32.jar
)
mkdir -p "$dir"
classpath=
for jar in "${jars[@]}"; do
  file=$dir/$(basename "$jar")
  [ -f "$file" ] || curl -sfL -o "$file" "$central/$jar"
  want=$(curl -sfL "$central/$jar.sha1" | cut -c1-40)
  echo "$want  $file" | sha1sum -c --quiet
  classpath=${classpath:+$classpath:}$file
done

geoid_commit=ede21c112c17ff13afe2b2e42011fbea57d76972
geoid_files=(
  "java/org/jmisb/elevation/geoid/Geoid.java 1b8452717501637e82c1caa997477299ab9e622239a3f42f95f5223eaa397160"
  "java/org/jmisb/elevation/geoid/Grid.java a8461e9ec8e46bc1a831224c90f1591380e51e869e3a848be59dcb685f063455"
  "resources/egm96.dat 2babe341e8e04db11447e823ac0dfe4b17f37fd24c7966bb6aeab85a30d9a733"
)
geoid_jar=$dir/jmisb-geoid-${geoid_commit:0:12}.jar
if [ ! -f "$geoid_jar" ]; then
  src=$dir/geoid-src
  rm -rf "$src" && mkdir -p "$src/classes"
  for entry in "${geoid_files[@]}"; do
    read -r path sha <<<"$entry"
    mkdir -p "$src/$(dirname "$path")"
    curl -sfL -o "$src/$path" \
      "https://raw.githubusercontent.com/WestRidgeSystems/jmisb/$geoid_commit/elevation/geoid/src/main/$path"
    echo "$sha  $src/$path" | sha256sum -c --quiet
  done
  javac --release 17 -d "$src/classes" "$src"/java/org/jmisb/elevation/geoid/*.java
  jar cf "$geoid_jar" -C "$src/classes" . -C "$src/resources" egm96.dat
fi
classpath=$classpath:$geoid_jar
echo "export CALLIOPE_JMISB_CLASSPATH=$classpath"
