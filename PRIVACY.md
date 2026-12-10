# Harbor Dock privacy policy

## Information on your PC

Harbor Dock stores its settings and pinned apps in your Windows user profile. The dock uses Windows APIs to display apps, window previews, and system controls. Harbor Dock does not transmit your pinned apps or window previews.

## Network requests

- Automatic update checks contact GitHub to check for and download newer Harbor Dock releases. Turn off automatic updates in **Settings → About**.
- The optional weather widget sends the city you enter and the coordinates returned for that city to Open-Meteo to fetch forecasts. The optional stocks widget sends the ticker symbols you configure to Yahoo Finance. Disable either widget to stop its requests. Their links can open external pages in your browser.
- Those providers receive the information needed to respond to requests, such as your network IP address. See the [GitHub privacy statement](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement), [Open-Meteo terms and privacy information](https://open-meteo.com/en/terms), and [Yahoo privacy policy](https://legal.yahoo.com/us/en/yahoo/privacy/index.html).

## Support diagnostics

Brightness diagnostics are off until you start a recording in **Settings → About**. A report contains the Harbor Dock version, the Windows build number when available, and fixed-format brightness checks. It excludes usernames, file paths, and brightness values. The local report is held in memory until you start another recording or quit Harbor Dock. You can copy it if you choose to share it yourself.

When automatic delivery is enabled in a build, the recording control explains that stopping an opted-in session sends the report to the project's private GitHub support repository through Cloudflare. Cloudflare uses the source IP to limit submissions, and the relay sends only the report contents to GitHub. You can avoid this transfer by leaving recording off. See the [Cloudflare privacy policy](https://www.cloudflare.com/privacypolicy/).

## Contact

For privacy questions, contact the maintainer, [Sagitit](https://github.com/Sagitit). Please keep personal details out of public GitHub issues.
