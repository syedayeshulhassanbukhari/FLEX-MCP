# When something does not work

**First press "Check my setup"** on the Home page of the FLEX MCP panel. It finds most problems and says how to fix them. Without the panel, run this in a terminal:

```
%USERPROFILE%\.robloxstudio-mcp\robloxstudio-mcp.exe --check
```

| What you see | What to do |
| --- | --- |
| No FLEX MCP button in the Plugins tab | Close every Studio window and open Studio again. Still missing: run the setup again. |
| The panel says Offline | Start your AI app; it starts the server. Then press Connect. |
| The panel stays on Connecting | Studio asks once whether the plugin may use `localhost`. Allow it: Plugins > Manage Plugins. |
| "Restart Claude first. The running server is older than this panel." | Restart all AI apps that use FLEX, not only Claude. |
| The AI app does not list the tools | Restart the app completely. Then run the setup again: an app that was open during the setup may have written its old settings back. |
| An older panel comes back | One of your apps still starts the original server. Check my setup names it; the setup fixes it. |
| "Windows protected your PC" | The program is not signed. More info > Run anyway, if you downloaded it from this project's Releases page. |
| Uploads are refused | Check my setup shows which permission of the Open Cloud key is missing, or that the user or group ID is not set. |
| Recording video fails | Install FFmpeg 8 or newer: `winget install Gyan.FFmpeg`, then restart the AI app. |
| The setup says NOT changed | The settings file of that app has a mistake in it. Paste the lines that the setup shows. |

To go back, close the app and rename its backup, `<file>.before-flex-1`, to the old name.

Still stuck? [Open an issue](https://github.com/syedayeshulhassanbukhari/FLEX-MCP/issues/new/choose) with the text of Check my setup. It never contains keys, but it can contain folder names from your PC.
