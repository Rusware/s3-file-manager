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
- The app connects only to the endpoints you configure, and to AWS sign-in for SSO. It sends no telemetry.
