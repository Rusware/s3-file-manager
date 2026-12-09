# Contributing

Thanks for helping! Bug reports, ideas and pull requests are all welcome.

- **Found a bug?** Open an issue with what you did, what you expected, and what happened.
  Say which system you're on and what kind of storage (AWS, MinIO, R2…). Leave out bucket names and keys.
- **Want a feature?** Open an issue first, so we can agree on the shape of it before you write code.

## Making a change

1. `cargo fmt` keeps the formatting consistent (CI checks it).
2. `cargo test` must pass. For anything that talks to S3, run the end-to-end tests against a
   throwaway server too (see *Tests* in the README). Never run them against a real account.
3. Keep it small and plain. Most of the app is in a handful of files; prefer extending what is there over adding new layers.
4. If you add an icon, re-subset `assets/lucide.ttf` (see the comment above `mod icon` in `src/theme.rs`).
5. If you add or update a dependency, regenerate the licence list:
   `cargo install cargo-about --features cli --locked`, then
   `cargo about generate about.hbs -o THIRD-PARTY-LICENSES.html`.

By contributing you agree that your work is released under the [MIT licence](LICENSE).
