# Security

Only the latest release gets security fixes.

## Report a problem

Please do not post details in a public issue. Use **Security → Report a
vulnerability** on GitHub if it is available. Otherwise open an issue that only
asks for a private contact.

Never send `~/.local/share/riff`: it holds your Apple Music login.

## What riff protects, and what it does not

- The browser is controlled through a pipe, with no network port. The daemon's
  socket accepts only your own user.
- Data folders are 0700, and the token file is 0600.
- Your Apple Music login is protected by these permissions, not by a keyring:
  other programs that run as your user can read it.
