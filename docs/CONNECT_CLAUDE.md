# Connect Claude to Ferryman

In Claude (claude.ai, or the desktop or mobile app), open Settings, then Connectors, choose
**Add custom connector**, and paste your Ferryman connector URL (for example
`https://ferryman.im/mcp`; your Ferryman dashboard's Connect page shows it). Claude opens a
Ferryman page that says what is asking to connect, the name it will act as and which projects
it will see. Tap **Send approval to my phone**, then tap **Approve** in the Telegram message
Ferryman sends you; the page finishes by itself and Claude is connected. Tap **Deny** instead
and nothing is connected; leave it and the request expires after ten minutes. No Telegram?
On that page choose **Use a pairing code instead**, press **Show pairing code** on your
dashboard's Connect page, and type the code (it works once, for ten minutes). Any other app
that supports remote MCP connectors connects the same way.

Setting up the server itself is in [MCP.md](MCP.md#connect-claudeai).
