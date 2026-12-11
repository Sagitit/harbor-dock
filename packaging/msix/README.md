# Microsoft Store package

Build on Windows x64 with the Rust Windows GNU toolchain and Microsoft's [MakeAppx tool](https://learn.microsoft.com/en-us/windows/msix/package/create-app-package-with-makeappx-tool). Use the identity name, publisher distinguished name, and publisher display name from **Product identity** in [Partner Center](https://partner.microsoft.com/dashboard). The app display name must match a name reserved for the product.

```powershell
./packaging/msix/build.ps1 -IdentityName '<Package identity name>' -Publisher '<Publisher>' -PublisherDisplayName '<Publisher display name>' -AppDisplayName '<Reserved app name>' -MakeAppx '<Path to x64 MakeAppx.exe>'
```

The script validates and writes an unsigned x64 MSIX under `target/msix`. Microsoft handles signing when it certifies the Store submission. A package built with a development identity is for local validation.

## Store listing and review

**Not Another Dock** is a customizable Windows 11 dock. Pin and launch apps, switch between open windows, preview windows, and access everyday controls from Quick Settings. Customize the dock's appearance, animations, and auto-hide behavior. Optional widgets include currently playing media, device battery levels, weather, and resource usage.

- Price **Free**. The app has no account requirement or in-app purchases.
- [Privacy policy](https://github.com/Sagitit/not-another-dock/blob/main/PRIVACY.md) and [support](https://github.com/Sagitit/not-another-dock/issues).
- Test by launching Not Another Dock from Start, pinning an app, opening Settings, and opening Quick Settings from the dock. The brightness slider and HDR controls depend on the hardware.
- The `runFullTrust` capability runs the existing Rust Win32 executable at standard user privilege. It uses Windows desktop APIs to observe and switch open windows, display previews, manage its dock, and provide desktop controls. Windows installs and updates the package. Starting on sign-in is optional and managed under Windows Startup apps.
- Upload at least one current PNG screenshot of the app when preparing the desktop listing.
