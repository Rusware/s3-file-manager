# Security

S3 File Manager handles cloud credentials, so security reports are taken seriously.

**Please don't open a public issue for a security problem.** Report it privately through GitHub instead:
on the repository's **Security** tab, choose **Report a vulnerability**. Include what you found, how to
reproduce it, and what an attacker could do with it.

You'll get an answer as soon as possible, and credit in the release notes if you'd like it.

## How the app treats your credentials

- Secret keys and SSO tokens are stored only in the operating system's credential store
  (Windows Credential Manager, macOS Keychain, Linux Secret Service), never in files.
- The accounts file holds names, regions, endpoints and access key IDs, but no secrets.
- The app connects only to the endpoints you configure, to AWS sign-in for SSO, and to GitHub to look for
  a newer version (which can be turned off under Settings). It sends no telemetry.

## How the app updates itself

- It asks GitHub for this project's latest release, and offers the update. Nothing is fetched or installed
  until you press **Update** and confirm.
- The installer is only ever taken from this repository's own releases, over HTTPS, into a private folder
  with a random name, and its size is checked against what the release says before it is started.
- The installers are not code-signed yet, so HTTPS to GitHub is what vouches for them.
