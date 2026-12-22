#!/bin/sh
# Starts the bot after two checks that save a confusing first hour.
set -eu

# YouTube breaks old yt-dlp versions within weeks, and the image's copy only gets older; YTDLP_UPDATE=off skips this.
case "${YTDLP_UPDATE:-on}" in
  off|false|0|no) ;;
  *) yt-dlp --update || echo "yt-dlp update failed; using $(yt-dlp --version)" ;;
esac

# Without a GPU a request takes ~17 s instead of ~1 s, and nothing else would explain why.
if [ -e /dev/dri ] || [ -e /dev/nvidia0 ]; then
  echo "GPU device found; the startup log names the one each model bound to (backend=Vulkan0)."
else
  echo "No GPU passed into the container: speech recognition will run on the CPU, which is slow."
  echo "See the Docker section of the README to pass one in."
fi

exec "$@"
