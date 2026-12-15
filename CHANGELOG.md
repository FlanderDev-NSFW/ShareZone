# Changelog

## 0.4.1

The first public release, under the GNU AGPL 3.0.

- **Start over without any device left:** after signing out of your only device you can sign in again. Others in your zones are asked to compare your account fingerprint first. For a lost device, whoever runs the server runs `sharezone-server reset-devices <username>`.
- **Windows:** the desktop app for Windows 10 and 11 (64-bit), with an installer. Tested under Wine only so far.
- **Android:** if the server can't be reached at start, the app says so and keeps trying, instead of showing the sign-in form.
- **Android:** "Is this really …?" appears right away when someone starts over, not only after the next sync.
- **Android:** "stay connected" no longer freezes the app.
- **Server:** someone added to a zone in the moment their app connects gets its live updates right away, not only after half a minute.
- **Android and desktop:** signing out asks first, warns on your only device, and explains what happens when the server can't be reached.
- **Linux:** start at login works from the first sign-in on; a file renamed right after it appeared is no longer missed.

Update the server and all apps in a zone together: older apps refuse people who started over.

## 0.4.0

- File transfers between devices, directly or through the relay, on Android and Linux.
