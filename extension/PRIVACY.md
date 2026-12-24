# Sluice Download Helper privacy policy

Sluice Download Helper connects Chrome to Sluice for Windows. It observes download and page requests to identify downloadable resources, display media controls and hand eligible downloads to the desktop application. Nothing is observed, read or passed on until you agree on the page that opens after installation. After that, automatic capture works without a separate click on the extension.

Chrome starts every download itself; the extension looks at it from there. Until Sluice has answered, for at most a few seconds, Chrome waits with putting the finished file in place. During attachment handoffs it may briefly hide download notifications across all windows in this Chrome profile. After a successful handoff it removes only the corresponding canceled Chrome download entry.

## Information handled

The extension processes page and resource URLs, page titles, referring pages, file names, request methods, user agent, media types, file sizes, playlist contents, which video on a page is playing and interactions used to control capture. URLs can contain private access tokens. It may read cookies matching a download address, including authentication cookies, so Sluice can download resources requiring sign-in. It does not run in incognito windows.

## Where data goes

Download details, including applicable cookies, are passed to the local Sluice companion through Chrome Native Messaging. The companion contacts download servers to retrieve files. The extension may request media playlists with browser credentials to identify stream qualities and protection. These requests can contact external hosting providers and follow redirects. The extension has no advertising or analytics service and does not sell data.

The use of information received from Chrome APIs adheres to the [Chrome Web Store User Data Policy](https://developer.chrome.com/docs/webstore/program-policies/user-data-faq), including the Limited Use requirements. It is used only to hand downloads and media to Sluice, and nobody, the developer included, reads it.

## Storage and controls

Host names of sites with a rule are stored locally and never sent anywhere. Clearing site preferences removes site rules and the temporary pause. Chrome download history, the extension's temporary access records and desktop task records remain separate.

Temporary request and media information is held in memory or Chrome session storage. Site button preferences are stored locally. The Windows app keeps separate local task records, including file details and URL paths. Saved request data is protected using Windows DPAPI for the current user. Removing the extension does not remove desktop tasks or downloaded files.

You can take your agreement back at any time: open the extension and choose Privacy and turning off. This stops all of the above and clears what the extension has noted about pages. Use Chrome's extension controls to restrict site access, disable or remove the extension. Manage capture preferences and remove tasks in Sluice. Review deletion options before removing files.

## Contact

Use the [Sluice project](https://github.com/WaziXuan/sluice) for support. Do not include cookies, private URLs or account details in public reports.
