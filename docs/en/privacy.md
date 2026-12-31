---
layout: privacy
lang: en
permalink: /en/privacy/
title: Snap Desk Privacy Policy
description: What Snap Desk stores on your device, when it sends images or text to online services, and how to manage and delete your data.
---

Last updated December 30, 2026

This policy applies to the Snap Desk desktop app published by bitdan. Snap Desk handles screen captures, recordings, pinned images and clipboard history on your device. When you use online recognition, translation or AI features, the app sends the content needed for that task to the selected service. Features and controls vary by version and platform.

## Local storage and deletion

- **Clipboard history and shelf.** When recording is enabled, Snap Desk saves copied text, images and file paths for search, pasting and reuse. This can include passwords. Pause recording before copying sensitive information or turn off clipboard history in settings. Existing entries remain until cleared. Delete individual items, clear the history or set limits by age, count and storage size. Automatic cleanup skips favorites, and clearing history keeps them by default. Delete favorites separately. Removing a file entry leaves the original file intact.
- **Screenshots and pins.** To let you revisit and edit captures, history may store a full-screen image on disk, including areas outside your selection, along with the selection and annotations. History has an entry limit. Turn off “Keep screenshot history after restart” to clear it on exit and startup. Closing a pin leaves separately saved images intact.
- **Recordings and exports.** Recordings contain the selected screen area and may include microphone or system audio if enabled. Disable unwanted inputs before recording. For editing, Snap Desk may store cursor movements, keystroke records and editing settings in its app data folder. After you delete the original recording, the app cleans up that editing data on the next launch. Delete recordings, screenshots and exports from their saved locations. Where available, you can set a retention period for automatically saved screenshots. Clearing history leaves manually saved files intact.
- **Settings and logs.** Preferences, folder paths, service addresses and model choices stay on your device for reuse until changed or removed. Troubleshooting logs may contain timestamps, app events, paths and error messages. Logs rotate by size. Clearing archived logs on the Logs page keeps the active log. To delete remaining logs, open the log folder, quit the app and remove the files. Delete exported diagnostic bundles separately.

## What online services receive

Before using an online feature, check your recognition and translation settings and the endpoint in the service configuration. The recipient is the operator of that endpoint, such as DeepL, Microsoft Azure, an AI provider or a third-party gateway you configure.

- **Online optical character recognition (OCR)** sends the image to the recognition service to extract text.
- **Online translation** sends typed, selected or recognized text and parameters such as the target language. Invoking selection translation can send the selection automatically. Screenshot translation may send an image to one provider for OCR and the resulting text to another for translation.
- **AI services with image input** can receive the screenshot directly along with task instructions to recognize or translate its contents. Using local OCR still sends the resulting text if you then use online translation.

Providers may also receive the model name, authentication details and network information such as your IP address. Their privacy policies and your account settings govern how they log, use and retain requests. Deleting local history cannot recall content already sent. Contact the provider to request deletion of remote data.

To keep content on your device, verify that both recognition and translation run locally and that neither service forwards requests. If unsure, avoid processing sensitive content with these features. Obtain any necessary permission before processing other people's information.

## Updates and resource downloads

Scheduled and manual update checks and downloads of the app, components or models connect to GitHub Pages, GitHub Releases or the relevant resource host. The host can see your IP address, request time and requested resource. These requests do not require screenshots, recordings or clipboard content. You can adjust the update check interval in settings.

## API keys and data security

Snap Desk stores saved service API keys in Windows Credential Manager, macOS Keychain or Linux Secret Service. It uses them to authenticate calls and connection tests to the corresponding service. Only give keys to trusted services and prefer HTTPS for remote connections. When you stop using a service, remove its credentials from the system credential store and revoke the key with the provider.

Use operating system account permissions and disk encryption to protect local files. Clear any separate copies in the system clipboard, backups or synced folders as needed. After uninstalling, check your chosen save folders and system credential store for remaining data.

## Contact and changes

We will publish changes here and update the date above. For questions, contact the maintainer through [Snap Desk on GitHub Issues](https://github.com/bitdan/snap-desk/issues). Posts are public. Please keep keys, private screenshots, raw logs and other sensitive information out of your report.
