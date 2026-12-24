# Security

Found a way to misuse FLEX? Please [report it privately](https://github.com/syedayeshulhassanbukhari/FLEX-MCP/security/advisories/new) instead of opening an issue. Never put a key into a report.

How FLEX protects you:

- The server only listens on this PC (`127.0.0.1`), unless you change that in the settings file. Using a tool needs a token from a file in your user folder. The status page `/health` needs none and shows the names of open places.
- Keys are stored as plain text in `%USERPROFILE%\.robloxstudio-mcp\.env`, like in other `.env` files: anyone who can read your files can read them. They are never shown again and never sent to the AI app.
- A saved key goes only to its own web address, and the Open Cloud key only to Roblox.
- Inserted Creator Store assets lose their scripts.

The AI app can change the open place and run code in it. Use apps you trust, and read what they ask to do.
