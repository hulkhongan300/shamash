# Automatic updates

Runs the published image on a Linux machine with Docker and keeps it current:
every merge to `main` builds `ghcr.io/hulkhongan300/shamash:main` on GitHub,
and this machine pulls it within about five minutes and restarts the bot. While
a song is playing, paused or queued, the restart waits for the music to end.
Nothing on the machine has to be reachable from outside. Its CPU needs AVX2:
`grep avx2 /proc/cpuinfo` must print something.

```
change ──► pull request ──► checks on GitHub
                                   │
                         review, press Merge
                                   │
                   ghcr.io/…/shamash:main is published
                                   │
         shamash-update.timer pulls it (≤ 5 min), restarts the bot once the music ends
```

## Install

From a checkout of this repo, on the machine that runs the bot:

```sh
sudo install -d -m 700 /opt/shamash
sudo install -m 644 deploy/compose.yaml /opt/shamash/compose.yaml
sudo install -m 600 .env /opt/shamash/.env          # your settings
sudo install -m 755 deploy/shamash-update.sh /usr/local/bin/shamash-update
sudo install -m 644 deploy/shamash-update.service deploy/shamash-update.timer /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now shamash-update.timer
sudo systemctl start shamash-update.service         # first pull and start, now
```

Without a GPU, delete the two `devices` lines from `/opt/shamash/compose.yaml`.

## Day to day

| To | Run |
| --- | --- |
| See what the updater did | `journalctl -u shamash-update -n 20` |
| Watch the bot | `sudo docker compose -f /opt/shamash/compose.yaml logs -f` |
| Update right now, unless a song is playing | `sudo systemctl start shamash-update` |
| Update even mid-song | `sudo docker compose -f /opt/shamash/compose.yaml up -d --pull always` |
| Pause updates | `sudo systemctl stop shamash-update.timer` |
| Stay on one version | set `SHAMASH_TAG=<tag>` in `/opt/shamash/.env` |
| Change settings | edit `/opt/shamash/.env`, then `sudo systemctl start shamash-update` |

The models, song cache and data live in the `shamash-data` volume, so an update
never downloads the models again. The previous image is removed once the new
one is running. The `compose.yaml` in the root of the repo uses a volume of its
own, so moving here from it starts with an empty song memory.
