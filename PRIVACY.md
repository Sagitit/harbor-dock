# Not Another Dock privacy policy

## Information on your PC

Not Another Dock stores its settings and pinned apps in your Windows user profile. The dock uses Windows APIs to display apps, window previews, and system controls. Not Another Dock does not transmit your pinned apps or window previews.

## Network requests

- Standalone builds contact GitHub for automatic update checks and downloads. Turn off **Automatic updates** in **Settings → About**. The Store build uses Microsoft Store updates.
- The optional weather widget sends the city you enter and the coordinates returned for that city to Open-Meteo to fetch forecasts. The optional stocks widget sends the ticker symbols you configure to Yahoo Finance. Disable either widget to stop its requests. Their links can open external pages in your browser.
- Those providers receive the information needed to respond to requests, such as your network IP address. See the [GitHub privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement), [Open-Meteo terms and privacy information](https://open-meteo.com/en/terms), and [Yahoo privacy policy](https://legal.yahoo.com/us/en/yahoo/privacy/index.html).

## Support diagnostics

Support recording starts only when you select **Start** or **Opt in** in **Settings → About → Diagnostics**. It captures the Not Another Dock version, the Windows build when available, and up to 128 recent app events. Each event contains a feature name, relative timing, and an outcome or numeric Windows error code. Covered areas include app and File Explorer launches, Quick Settings, brightness and HDR, power modes, Wi-Fi and Bluetooth, sound and microphones, graphics recovery, settings writes, weather and stocks, and the standalone updater. These details help the maintainer reproduce bugs and tell a missing Windows capability apart from a failed action.

Support reports exclude usernames, window titles, file paths, command arguments, clipboard contents, screenshots, network names, device IDs, widget inputs, and brightness and volume values. Not Another Dock keeps the report in memory until you start another recording or quit. **Copy support log** lets you inspect it locally or share it yourself. A hard crash or restart can end the session and lose the in-memory report.

The Store build keeps support reports local. In standalone builds with automatic delivery enabled, **Stop** sends a nonempty report through Cloudflare to a private GitHub repository accessible to the maintainer and authorized collaborators. Cloudflare uses the connecting IP address for rate limits, and the relay sends the report without that address to GitHub. Repository access controls apply to stored reports. See the [Cloudflare privacy policy](https://www.cloudflare.com/privacypolicy/) and [GitHub privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement).

Leave recording off or click **Discard recording** before stopping to prevent delivery. Discard clears the ongoing recording and invalidates late results from it. For questions about a report that has already been sent, contact the maintainer below.

Not Another Dock separately keeps a capped local maintenance log in its temporary folder for startup, graphics recovery, and updater troubleshooting. The app does not attach that file to support reports.

## Contact

For privacy questions, contact the maintainer, [Sagitit](https://github.com/Sagitit). Please keep personal details out of public GitHub issues.
