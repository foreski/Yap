# Yap bots (Python)

A Yap bot is a **real account**: it has its own username, its own id, its own place in member
lists, and it authenticates with its own token. It is not a person's session wearing a hat, and it
has no password at all — the token is the whole credential.

Bots are created in the developer portal (`getyap.dev/developer` → **New Application**), which
shows the token once. Only its SHA-256 is stored on the server, so a lost token is rotated there, not
recovered.

## What a bot can do

Inside a space it was invited to, a bot is an ordinary member: the same permission bits decide what
it can read, send, rename or manage. It cannot do account-level things — create spaces, open DMs,
manage friends, publish E2EE keys, or manage API keys and bots — because those belong to people
(`403 forbidden`). The full contract is in [`docs/protocol.md`](../../../docs/protocol.md#bots).

Two consequences worth knowing before you build:

- **Encrypted spaces stay sealed.** A bot has no key, so it receives `yap1:` envelopes and this
  library skips them.
- **Joins are events.** `MemberJoin{space_id, member}` arrives when somebody accepts an invite or a
  bot is installed, so a welcome message is a handler on that event. DMs have no join step, and a
  re-join that changes nothing sends nothing.

## Run the example bot

```sh
cd client/bots/python
python -m venv .venv && . .venv/bin/activate    # Windows: .venv\Scripts\activate
pip install -r requirements.txt

export YAP_SERVER=https://api.getyap.dev
export YAP_BOT_TOKEN=yapbot_...                  # from the panel, shown once
python -m bots.polly
```

Then invite the bot into a space like a person and type `!help`. Commands: `!ping`, `!roll 2d6`,
`!8ball <question>`, `!help`. Type `/` in the composer and its slash commands (`/ping`, `/roll`) are
listed there.

`bots/yapper.py` is the bot for the account whose token sits in `.env` (gitignored). It loads that
file itself, so `python -m bots.yapper` needs no exported variables: `!ping`, `!id`, `!say <text>`,
`!faq [topic]`, `!help`. Its welcome text and FAQ answers live in `bots/yapper.json`, so they can
change without touching code.

The welcome fires on `MemberJoin`, in the first text channel of that space the bot can see.
Installing the bot sends the event for the bot itself, which it ignores; so do joins in spaces it
cannot see and spaces with no text channel.

## The Yap AIO bot

`aio/` is **Yap AIO**, the all-in-one bot: one account for moderation (bans, kicks, warnings, mutes),
automod (filtered words, invite links, mention floods, spam), audit logging, tickets with a
reaction panel, reaction roles, welcome and auto-role, tags and autoresponders, reaction polls,
and the usual info commands.

```sh
python -m aio
```

It reads the same `.env`, so `YAP_BOT_TOKEN` is all it needs. Its own state (settings,
warnings, tags, tickets, mute expiries) is `aio/aio.db`, gitignored; message content is never
written there. See [`aio/README.md`](aio/README.md) for the permissions it needs, every
command and what it deliberately does not do.

## Write your own

```python
import asyncio
from yapbot import Bot, Context

bot = Bot("https://api.getyap.dev", "yapbot_...", prefix="!")

@bot.command("hi", help="say hello")
async def hi(ctx: Context):
    await ctx.reply(f"hello {ctx.author}")

@bot.event("message")
async def every_message(message):
    ...  # plain text only; sealed bodies are filtered out before commands run

asyncio.run(bot.run())
```

`pip install yapbot` installs the release from PyPI (Python 3.10+, gateway stubs included);
`pip install client/bots/python` installs the same package from this checkout. Only `yapbot`
is imported — no top-level `yap` package, so nothing collides with the unrelated `yap` project
on PyPI. The full class and method reference is at
<https://docs.getyap.dev/python-api>.

`Context` carries `channel_id`, `space_id`, `message_id`, `author`, `content`, `args`, plus
`reply()` and `history()`. Handlers may be sync or async, run concurrently, and a failing handler
is logged and answered once with an apology rather than killing the connection.

The library reconnects with backoff on network errors. A rejected or revoked token raises
`BotStopped`: rotating the token in the panel is the only fix, so it does not spin.

## Slash commands

`@bot.slash` publishes a command for the client's `/` menu — name and description on the left, the
bot's name on the right, the way Discord shows an app's commands. Picking one only fills the input
with `/name ` and invoking it is an ordinary message, so the same command works in the desktop app,
the panel and the Roblox overlay, and any member can still type it by hand.

```python
@bot.slash("kiss", description="kiss someone")
async def kiss(ctx: Context, who: str = ""):
    await ctx.reply(f"*kisses {who or ctx.author}*")
```

The bot publishes its list when it connects (`PUT /bots/{id}/commands`), replacing whatever it had
before. Names are 1-32 of `a-z`, `0-9`, `-` or `_` (lower-cased for you), descriptions up to 100
characters, at most 25 commands. Decorators stack, so one function can answer both forms:

```python
@bot.command("roll", help="roll dice")
@bot.slash("roll", description="roll dice")
async def roll(ctx: Context, spec: str = "1d6"):
    ...
```

## Protocol stubs

`yapbot/_proto/gateway_pb2.py` is generated from `server/proto/proto/yap/v1/gateway.proto`
and committed so the bot runs from a fresh clone. Regenerate it after a schema change:

```sh
pip install grpcio-tools
sh gen-proto.sh
```

`gen-proto.sh` writes the generated module into `yapbot/_proto/`, where the wheel ships it.
There is no top-level `yap/` directory anymore: the protobuf package name stays `yap.v1`,
but the file lives under `yapbot`, so `yapbot` is the only import.

The wire format is what the desktop client speaks: one WebSocket binary message per protobuf
`Frame`, `Hello` with the token inside the frame (never in the URL), `Ping` at least every
`heartbeat_ms`, then `MessageCreate` / `SendMessage` with a nonce.

## Keeping the docs honest

The reference page (`https://docs.getyap.dev/python-api`, source in
`docs-site/public/python-api.html`) is hand-written, so two scripts keep it in step with the
package. Both run on a bare `python3` — no aiohttp, no protobuf, no install — because they read
the source with `ast` instead of importing it:

```sh
python scripts/check-python-docs.py             # exit 1 if a public name, method, decorator or event is undocumented
python scripts/gen-python-reference.py --compare docs-site/public/python-api.html
```

The first is the drift guard: it walks `yapbot/__init__.py` exports, every public member of
`Bot`, `Context` and `Rest`, the decorators, and the ops in `server/proto/proto/yap/v1/gateway.proto`
that the library can deliver to `@bot.event`, then fails on anything the page does not mention.
The second checks the parts a presence check cannot: that each `Rest` method's signature and HTTP
request on the page still match `rest.py`.

Without `--compare`, `gen-python-reference.py` prints the Rest table rows in the page's own shape,
so a new method is pasted in rather than typed. `--format md` prints the same rows as Markdown and
`--section Messages` narrows it to one table. Notes come from each docstring's first line, so
review the prose after generating; the signature and the path are the parts never to edit by hand.

## License

The wrapper is AGPL-3.0-only, like the server — see [`LICENSE`](LICENSE). Building and
publishing it under another license means changing `pyproject.toml` and this file together.

## Releasing

Push a tag whose version matches both `pyproject.toml` and `yapbot.__version__`:

```sh
git tag python-v0.1.2
git push origin python-v0.1.2
```

`.github/workflows/publish-python.yml` checks the tag, builds the sdist and wheel, and
uploads them with PyPI Trusted Publishing — no API token or `twine upload`. Before the
first run, add a pending publisher for `yapbot` on PyPI with owner `foreski`, repository
`Yap`, workflow `publish-python.yml` and environment `pypi`. The first successful upload
creates the project, and later tags use the same publisher.
