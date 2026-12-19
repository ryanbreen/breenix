# less option inventory

The reference is Debian less 668-1. The image digest and package revision
are in [golden/ORACLE](golden/ORACLE). The inventory uses the top-level
entries in [less(1) 668, OPTIONS](https://manpages.debian.org/trixie/less/less.1.en.html#OPTIONS).
Short and long spellings on the same entry count once. The two daily
commands `+G` and `+F` share the single initial-command entry in the full
list. The end-of-options delimiter has its own entry and a dash-leading
operand in the files case.

Of the 90 entries, the 81 below cover interactive paging. Help, version,
pipe logging (`-o`, `-O`), persisted marks (`--save-marks`) and preprocessor
exit warnings (`--show-preproc-errors`) are outside the count. The other
three entries have explicit errors. The compiled-keys case loads the binary
format observed with lesskey 668 through bcapture. Terminal mouse reports are unavailable for
`--mouse`, `--MOUSE` and `--wheel-lines`. The manual cases lesskey,
compiled-file, mouse, reverse-mouse, and wheel cover missing key files and mouse errors.

The tables link options to scripted steps in [manifest.json](manifest.json).
The screen, cursor, terminal attributes and exit results come from
`bcapture --linux` running those steps. Some options affect terminal output
sequences, buffer policy or future input. Their screen cases exercise them
in combination. They do not measure memory use or terminal traffic. In
particular the follow-name case changes the interrupt key on a static
file, and pipe-close uses a finite input. The [host PTY cases](../tests/pager.py)
also replace a followed file with another of the same length and check
non-UTF-8 bytes in the initial search, prompt and file name.

## Prompts and display

| Entries | Screen cases |
| --- | --- |
| `-m` | medium |
| `-M` `--file-size` | long, file-info |
| `-n` | no-lines |
| `-P` `--use-backslash` | custom |
| `-D` `-J` `--use-color` `--status-col-width` `--line-num-width` | status |
| `-N` `-S` | columns |
| `-R` | columns, colors, palette |
| `-F` | short |
| `-X` | keep-screen |
| `-s` `-~` | squeeze |
| `-c` `-h` `-y` `-z` | window |
| `-C` `-q` `--no-keypad` `--no-vbell` | quiet |
| `-d` `-Q` `--redraw-on-quit` | dumb |
| `-e` | eof-twice |
| `-E` | eof-once |
| `-K` | interrupt |
| `-r` `-f` | raw |
| `-u` | overstrike |
| `-U` | controls |
| `--proc-backspace` `--proc-return` `--proc-tab` | process |
| `--PROC-BACKSPACE` `--PROC-RETURN` `--PROC-TAB` | literal-controls |
| `-x` | tab-stops |
| `--modelines` | modeline |
| `-w` | unread |
| `-W` `--status-line` | unread-line |

## Searching

| Entries | Screen cases |
| --- | --- |
| `-i` | search |
| `-a` `-I` | skip-screen |
| `-A` | skip-target |
| `-j` `-p` | jump, startup-shift |
| `-g` | one-match |
| `-G` | no-match-color |
| `--incsearch` | incremental |
| `--search-options` | literal-search, across |
| `--no-histdups` | history |
| `--match-shift` | match-shift, startup-shift |

## Tags and multiple files

| Entries | Screen cases |
| --- | --- |
| `-t` | tag |
| `-T` | tag-file |
| `--` | files |
| `-"` | quotes |
| `-L` | no-open |
| `--lesskey-src` | custom-keys |
| `--lesskey-content` | inline-keys, key-sequence |
| `+` | last, follow |
| `--follow-name` `--intr` | follow-name |
| `-b` `-B` `--exit-follow-on-close` | pipe-close |

## Headers and word wrap

| Entries | Screen cases |
| --- | --- |
| `--header` `--no-number-headers` | header, fixed-title |
| `--no-search-header-lines` | skip-head |
| `--no-search-header-columns` | skip-cols |
| `--no-search-headers` | skip-both |
| `-#` `--rscroll` | shift |
| `--wordwrap` | wrap |

Text key bindings follow [lesskey(1) 668](https://manpages.debian.org/trixie/less/lesskey.1.en.html).
The pager supports bindings to its own actions, including sequences and
extra input. Unsupported action names produce an error. The tag reader
accepts traditional tab-separated ctags records with line numbers or
delimited searches. It does not execute editor commands from a tags file.
