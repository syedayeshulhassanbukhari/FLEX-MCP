// Starts a server with the given command and checks that it lists its 54 tools:
// node tests/tools.mjs docker run -i --rm flex
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";

const [command, ...args] = process.argv.slice(2);
const server = spawn(command, args, { stdio: ["pipe", "pipe", "inherit"] });
const send = message => server.stdin.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const finish = (code, text) => { console.log(text); server.kill(); process.exit(code); };
setTimeout(() => finish(1, "no answer in 30 s"), 30_000);
server.on("exit", code => finish(1, `the server ended with ${code}`));

createInterface({ input: server.stdout }).on("line", line => {
  const { id, result } = JSON.parse(line);
  if (id === 1) {
    send({ method: "notifications/initialized" });
    send({ id: 2, method: "tools/list" });
  } else if (id === 2) finish(result.tools.length === 54 ? 0 : 1, `${result.tools.length} tools`);
});
send({ id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "test", version: "1" } } });
