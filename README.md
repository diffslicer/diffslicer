<div align="center">
    <img src="./images/logo.svg" width="256"/>
    <h2>Diffslicer</h2>
    <p>Make code review a piece of cake!</p>
</div>


This project's sole purpose is to simplify human reviews by spliting huge requests
into smaller reviewable chunks.

Here's the core loop for using it:

1. make\generate changes
2. Open diffslicer on a particular branch or on staged changes
3. Review and make comments
4. Click "Copy comments" button and paste them to your LLM.
5. Repeat from step 1

To share feedback you received with an agent, open a review in **Reviews**
and click **Copy all comments**. This copies the review message followed by
its comments with file paths and line ranges, skipping outdated comments
and later discussion.

### Main features

* Split large diffs into small reviewables
* Exclude tests from the review
* Full LSP integration for code intelligence
* However and go-to-defenition support
* GitHub, GitLab, and Gitea integration for forks, pull requests, and merge requests
* Small token usage upon split

### Desktop language

Choose **Settings → UI settings → Appearance → Language** to change the
interface and the language requested for new patch titles. The default is
English (US), saved as `en-US` in `settings.json`. Labels for non-code and
unassigned changes follow the interface language. Cached model titles stay
as written until you choose **Regenerate split**.

To add a language, copy [en-US.yml](./crates/diffslicer-desktop/locales/en-US.yml)
to `<tag>.yml` in the same directory. Use the same IETF BCP 47 tag for the
filename and the catalog's `id`, for example `en-GB`, `pt-BR` or `zh-Hant-TW`.
Set `name` to the display name and translate the values, preserving the
keys and `%{placeholders}`. The desktop discovers catalogs at build time.

For counted messages, use the [i18next plural suffixes](https://www.i18next.com/translation-function/plurals)
your language needs (`_zero`, `_one`, `_two`, `_few`, `_many`, `_other`).
Use `%{count}` wherever the number appears. An explicit `_zero` overrides
the normal rule for 0. If a form is missing, the desktop tries `_other`
in the same catalog before falling back to English.


### Verification pass

Actually we don't just let LLM decide on ordering for review.
We use LSP before and after the split. The main algorithm is as follows:

* We parse git diff
* We find all references between symbols to build a graph
* Topologically sort all hunks in the diff
* Pass compressed text to the LLM
* After we get a reply we verify the order, by comparing it to our built graph

### Library usage

Currently it's not possible, however the split functionality is available as a library at [crates/diffslicer-core](./crates/diffslicer-core/)


## Installation

You can see all availalbe artifacts at releases page:

https://github.com/diffslicer/diffslicer/releases/latest

Available artifacts:

* Windows .exe (x64)
* Apple dmg (x64 and arm64)
* Deb (x64 and aarch64)
* Rpm (x64 and aarch64)
* AppImage (x64)
* Tarball (x64)


### deb-get

Setup the [deb-get](https://github.com/wimpysworld/deb-get) package.

Until it's merged to the upstream, you have to add the deb-get package definition manually:

Place the following contents at `/etc/deb-get/99-local.d/diffslicer-desktop`

```
DEFVER=1
PRETTY_NAME="Diff slicer"
WEBSITE="https://github.com/diffslicer/diffslicer"
SUMMARY="Make code review a piece of cake!"
ARCHS_SUPPORTED=amd64 arm64
get_github_releases "diffslicer/diffslicer" "latest"
if [ "${ACTION}" != "prettylist" ]; then
    URL=$(grep -m 1 "browser_download_url.*${HOST_ARCH}\.deb\"" "${CACHE_FILE}" | cut -d '"' -f 4)
    VERSION_PUBLISHED=$(cut -d '_' -f 2 <<< "${URL}")
fi
```

Once it's done you should be able to install\update the package.

```bash
deb-get update
deb-get install diffslicer-desktop
```

### AUR

```bash
paru -S diffslicer-desktop
# Or if you want to use latest versions
paru -S diffslicer-desktop-git
```

### Scoop (windows)

```
scoop bucket add https://github.com/diffslicer/scoop-diffslicer.git
scoop install diffslicer
```

### Homebrew (macos)

```bash
brew tap diffslicer/diffslicer
brew install --cask diffslicer/diffslicer/diffslicer
```

The first launch might be blocked because of missing signature. To fix that you need to run:

```bash
xattr -d com.apple.quarantine /Applications/diffslicer-desktop.app
```
