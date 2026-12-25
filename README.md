# mal-tui

A Rust-based CLI/TUI for interacting with MyAnimeList integrated with ani-cli for streaming anime episodes.  
Inspired by [ani-cli](https://github.com/pystardust/ani-cli).


# Overview

`mal-tui` allows you to log in with your MyAnimeList account, browse seasonal anime, search titles, view your lists, and play episodes directly in `mpv`, which will automatically update your animelist when you decide to watch something.
It combines **MAL integration** with **ani-cli-style playback** in a single lightweight terminal application.


# Showcase

### Launch
![Launch](docs/1.png)

### Overview
![Overview](docs/2.png)

### Season List
![Season List](docs/3.png)

### Anime Search
![Anime Search](docs/4.png)

### Anime List
![Anime List](docs/5.png)

### Related Series
![Related Series](docs/7.png)

### Profile
![Profile](docs/6.png)


# Download

<details>
<summary><strong>AUR (Arch)</strong></summary>

```bash
yay -S mal-tui
````

Run with:

```bash
mal-tui
```

</details>

<details>
<summary><strong>Build from Source</strong></summary>

```bash
git clone https://github.com/swstl/mal-tui.git
cd mal-tui
cargo build --release
```

Run with:

```bash
./target/release/mal-tui
```

</details>


# Features

* **User Login** — authenticate with your MAL account
* **Overview** — seasonal highlights at a glance
* **Top** — MyAnimeList rankings (all, airing, upcoming, tv, ova, movie, special, popularity, favorite)
* **Season List** — browse anime by season
* **Anime Search** — quickly find shows
* **Anime List** — check and update your MAL lists
* **Manga** — browse your manga list, search, and the rankings, track status, score and chapters read, and read chapters right in the terminal (pages come from MangaDex; the reader needs a terminal with image support, such as Ghostty or kitty), and read novels (light novels) from your own EPUB files
* **Profile** — view your MAL profile info
* **Episode Playback** — stream anime in `mpv` with automatic list update in MyAnimeList
* **Airing Countdowns** — see when the next episode airs, from AniList
* **Recommendations** — press `r` on the synopsis in the anime popup (AniList)
* **Resume Playback** — an unfinished episode continues where you left it ("Play from start" begins again)
* **Discord Rich Presence** — show the anime and episode you are watching on your Discord profile (off by default, [setup](#discord-rich-presence))


## AniList List Sync
Run `mal-tui --anilist-login` to copy status, progress and score from MAL to AniList. It goes one way only. `--anilist-logout` turns it off.


## Characters
Press `c` in the anime popup for the characters and their voice actors, with portraits (from AniList). `v` switches between Japanese and English voices.


## Trailers
Press `t` in the anime popup to watch the trailer. It plays in `mpv`, which needs [yt-dlp](https://github.com/yt-dlp/yt-dlp) for this, and opens in the browser otherwise.


## Discord Rich Presence
1. Create an application at <https://discord.com/developers/applications>. Its name is what Discord shows after "Watching", so `mal-tui` is a good choice.
2. Copy its Application ID.
3. Run `mal-tui -e` and add:

```toml
[discord]
enabled = true
client_id = "your application id"
```

The Discord desktop app has to be running on the same machine. Adult titles are never shown.


## Keybindings
Configs can be generated and edited using `mal-tui -e`.

By default, the keybindings are:
- `Tab` (and `shift + Tab`) - Switch between different screens
- `h`, `j`, `k`, `l` (vim keys) or arrow keys for navigation
- `Ctrl + <key>` - Move to other parts of the same screen
- `Enter` / `Space` - select anime or other item
- `q` - Close popup
- Manga details open in the same popup as anime: `Read` opens the reader, the other buttons mark the next volume, remove the manga from your list, or open its MAL page, and the dropdowns change status, score and chapters read
- Manga reader: `→`/`l`/`Enter`/`Space` next page, `←`/`h`/`Backspace` previous page, `n`/`p` next/previous chapter, `r` retry a page that failed to load, `q` close. Reaching a chapter's last page marks it read on MAL
- Novel reader (set `novel_library` in the config to the folder with your EPUB files; books are matched to your MAL entry by series name): `→`/`l`/`Enter`/`Space` next page, `←`/`h`/`Backspace` previous page, `↑`/`↓` scroll a line, `n`/`p` next/previous chapter, `[`/`]` previous/next volume, `t` table of contents, `q` close. Your place in each book is remembered, and reaching the end of a volume counts it as read on MAL. DRM-protected books can't be opened
- `?` - Show all keybindings (reflects your config)
- `Ctrl + c` - Quit application

## Disclaimer

`mal-tui` is designed to work best in [kitty](https://sw.kovidgoyal.net/kitty/) but should also work in any terminal that supports the **kitty graphics protocol** (for inline images and enhanced rendering).  
Other terminals will work for basic functionality, but screenshots, covers, and some UI features may not display correctly.


# Credits

* [ani-cli](https://github.com/pystardust/ani-cli) - for fetching the episodes
* [jikan](https://github.com/jikan-me/jikan) - for extra info not provided by the regular api

