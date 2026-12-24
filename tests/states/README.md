# Saved test states

Saved states of Oscairn Matriarch (`org.oscairn.matriarch`), one folder per published version, each written by that
version's `state.save`. `cargo test` opens every `.state` here through the plugin's CLAP entry points
(`the_saved_states_of_every_release_open_and_sound`): each must load, save the same bytes again and sound. The
`oscairn/packages` `state-check` job plays the same files with the published builds.

- `default.state`: a fresh instance.
- `quad-ping-pong.state`: 4-note paraphony through the ping-pong delay at its longest time, 680 ms.
- `series-patched.state`: the filters in series with raised resonance, and one patch cord.

They are written by `write_the_states` in `crates/matriarch-clap/tests/plugin.rs`, run on the release's own tag:

```sh
cargo test -p oscairn-matriarch --test plugin write_the_states -- --ignored
```
