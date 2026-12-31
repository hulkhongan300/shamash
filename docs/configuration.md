[← Back to the README](../README.md)

# Configuration

Settings come from the environment, or from the `.env` file in the folder the
bot is started from (or one above it). Real environment variables win over the
file. A malformed number or true/false value stops the bot at startup instead
of silently falling back to a default. Anything unknown in `AMBIGUOUS_POLICY`
means `ask`.

## Settings

**Discord**

| Variable | Default | Description |
| --- | --- | --- |
| `DISCORD_TOKEN` | required | Bot token from the developer portal |
| `VOICE_CHANNEL_ID` | required | The voice channel the bot watches and joins |
| `ALERT_CHANNEL_ID` | system channel | Text channel for the dashboard and every other message. Without it, the server's system channel is used, then the first text channel |
| `STICKY_DASHBOARD` | `false` | Move the dashboard back to the bottom after any message in its channel, once the chat has been quiet for 3 seconds. Asks Discord for message events (not their content). Each move marks the channel unread, and another bot posting there keeps it moving |

**Listening**

| Variable | Default | Description |
| --- | --- | --- |
| `WAKE_WORDS` | `groovy` | Comma-separated wake words. See [Choosing wake words](#choosing-wake-words) |
| `WAKE_MODEL` | Parakeet TDT+CTC 110M | The small, always-loaded model. A `.gguf` path or a Hugging Face model id |
| `REQUEST_MODEL` | Cohere Transcribe 2.0 Nano | The large model, loaded on first use. A `.gguf` path or a Hugging Face model id. `PARAKEET_MODEL` is the old name and still works |
| `ASR_PROMPT` | an example request | Example text for models that take a prompt (Whisper does). `off` disables it |
| `SENTENCE_CHECK` | on with the default `REQUEST_MODEL` | Let the large model listen once to each finished sentence the small one heard no wake word in. Catches accents, for one run of the large model per sentence said. Off by default with any other model |
| `ASR_LANGUAGE` | detected | ISO-639-1 codes, such as `en` or `en,pt`. See [The two models](#the-two-models) |
| `ASR_ENGINE` | `direct` | `direct` runs transcribe.cpp in-process. `handy` shells out to the Handy app, for comparing engines only |
| `VOICE_DIAG` | off | Set to `1` to log how loud each speaker is |
| `MODEL_DOWNLOAD` | on | Download a missing model at startup. `off` makes a missing model an error instead |
| `YTDLP_UPDATE` | on | Docker only: update yt-dlp at every start. `off` keeps the image's copy |

**Finding songs**

| Variable | Default | Description |
| --- | --- | --- |
| `RESOLVE_BUDGET_MS` | `2500` | How long the catalog lookup may take in total |
| `AMBIGUOUS_POLICY` | `popular` | When several artists recorded the title asked for: `popular` plays the one with at least 3 times the plays of the others and offers the choices when none has, `ask` always offers the choices, `auto` always plays the most-played one |
| `SEARCH_CANDIDATES` | `8` | How many YouTube results a request is scored against, 1 to 50 |
| `MATCH_THRESHOLD` | `90` | The lowest score an upload may have and still play without asking |
| `UNVERIFIED_CHOOSER` | `true` | When no catalog knows the song, offer the YouTube results as a choice. With `false`, the bot only plays the miss tone |
| `LLM_ENDPOINT` | unset | An Ollama-compatible endpoint that rewrites misheard transcripts. See [The rewrite stage](#the-rewrite-stage) |
| `LLM_MODEL` | `llama3.2` | The model to use at that endpoint |
| `LIBRARY_PATH` | `data/library.json` | Where picked songs are remembered (Docker: `/data/library.json`, in the volume). `off` remembers nothing |

## The two models

The models are loaded differently, which is the whole reason there are two:

| | `WAKE_MODEL` | `REQUEST_MODEL` |
| --- | --- | --- |
| Loaded | at startup, always resident | on first use, then resident |
| Runs | every 250 ms while someone is talking | once per finished sentence, or only those with the wake word (`SENTENCE_CHECK`) |
| Job | hear one short word | turn the whole utterance into text |
| Default | `parakeet-tdt_ctc-110m` | `cohere-transcribe-2.0-nano` |

Either setting takes a path to any `.gguf` that transcribe.cpp supports, or a
Hugging Face id resolved against the local cache. A model id that is not in the
cache yet is downloaded on startup. To fetch the defaults yourself instead:

```sh
huggingface-cli download handy-computer/parakeet-tdt_ctc-110m-gguf parakeet-tdt_ctc-110m-Q8_0.gguf
huggingface-cli download handy-computer/cohere-transcribe-2.0-nano-gguf cohere-transcribe-2.0-nano-Q8_0.gguf
```

**GPU.** Inference runs on the GPU through ggml's Vulkan backend when it is
available, and on the CPU otherwise. The startup log names the device each
model bound to (`backend=Vulkan0 device=Vulkan0`), so a fall back to the CPU
is visible.

**Why Cohere Nano?** On 108 synthesised English requests it wrote the song and
artist exactly right 62 times, against 42 for Parakeet v3 and 67 for Whisper
large-v3-turbo, which took about ten times as long. It knows 14 languages,
Portuguese and Spanish included. For any other language, use Whisper, which
needs a GPU (about 1 s per short request, against about 17 s on a CPU):

```sh
REQUEST_MODEL=handy-computer/whisper-large-v3-turbo-gguf/whisper-large-v3-turbo-Q8_0.gguf
```

**The prompt.** Whisper is given an example request as a prompt (`ASR_PROMPT`,
by default "Groovy, play Dracula by Tame Impala. Play Bohemian Rhapsody by
Queen."). It continues in the style of its prompt, so names come back spelled
as names. With `ASR_PROMPT=off` it wrote "Taman Pala" for Tame Impala. Models
that cannot take a prompt, the default included, ignore it.

**Language.** `ASR_LANGUAGE` takes ISO-639-1 codes: `en`, `pt` or `es`. It
does not take `pt-PT`, `pt_PT` or `Portuguese`. Pinning one language makes
Whisper render other languages as English words, and a misheard title is a
wrong song. For a channel that speaks English and Portuguese, set `en,pt`: the
model detects the language. If it reports one outside the list, as Whisper
can, the bot transcribes again as the first code; the default model does not
report what it picked. Each model keeps only the codes it knows,
so the English-only wake model just uses `en`. The bot will not start if a
model knows none of them. Unset, the model detects among all the languages it
knows. Some models (Canary, Nemotron) produce no text without a hint, so set
one for those.

### Portuguese

Commands can be said in Portuguese ("groovy, toca Garota de Ipanema"; see
[usage](usage.md)). The default request model writes Portuguese, and so do
Whisper and Parakeet v3; Parakeet v2 does not:

```sh
ASR_LANGUAGE=en,pt
```

The wake model knows only English: in tests with four synthesised Portuguese
voices it woke on 2 of 32 Portuguese commands. With `SENTENCE_CHECK` on, as it
is by default, the request model caught most of the rest (22 of 32 in all).

## Choosing wake words

Pick a word of two or more syllables that nobody in the channel says to each
other. A one-syllable word is too short for the speech models to tell apart
from ordinary speech. `bot` used to be a default. The small model often wrote
it as "but", so it had to answer to "but" too, and then every sentence that
opened with "but" was a song request.

A command is a wake word, then "play", "put on" or "throw on", perhaps asked
politely: "groovy play Dracula", "hey groovy, could you please put on Dracula".
The polite words are "can you", "could you", "would you", "will you" and
"please". Nothing else wakes the bot: not "groovy" on its own, not "hey groovy,
Dracula", not "groovy late". So "that's so groovy" is left alone, and so is
"could you play that again" without the wake word in front of it.

The wake word is matched by sound, not spelling, because the speech models
rarely spell it right: "groovy play" comes back as "ruby play", "rove played"
or "Roovy, play". A word counts when it has the wake word's consonants (or all
but the first) and ends the same way, in a vowel or not. The wake model's "b"
also counts as "v", since it writes "ruby" for "groovy"; the request model's
does not, so "Ruby, play your card" plays no song. A wake word with fewer than
three consonants, such as `bot`, must be heard exactly.

Matching by sound lets in words that sound like the wake word. In tests with
synthetic voices, "Harvey, would you play the next round?" and "I'll drive,
can you play some music?" were both taken as requests. Pick a wake word that
sounds like nobody's name in the channel.

## The rewrite stage

Speech-to-text writes a name as whatever letters it hears, such as "hoolig bts"
for "Hooligan, BTS", and a catalog can only match what it is given. A small
instruction model is good at guessing what was meant. Set `LLM_ENDPOINT` to try
it:

```sh
LLM_ENDPOINT=http://localhost:11434
LLM_MODEL=llama3.2
```

It is off by default, because the catalog already corrects most mishearing for
free. It is one HTTP request per command, limited to three seconds. Whatever
goes wrong, whether the endpoint is down, the model is missing or the reply is
not a song, the bot falls back to the words it heard. The rewrite is tried as a
second reading alongside the transcript, never instead of it.

## Tuning

These constants in the code decide how listening behaves:

| Constant | Default | Raise it to |
| --- | --- | --- |
| `wake::WAKE_WINDOW` | 2 s | hear a slower wake word, at the cost of more audio per check |
| `wake::WAKE_HOP` | 250 ms | use less GPU on a busy channel, at the cost of a later first tone |
| `wake::ARM_TTL` | 8 s | give people longer to say the request after a bare wake word |
| `segment::HANGOVER_FRAMES` | 640 ms | survive longer pauses inside a request, at the cost of a slower answer |
| `player::DUCK_VOLUME` | 20% | lower the music less while someone talks to the bot |

Measure a change with the [offline harness](troubleshooting.md#testing-without-discord).
