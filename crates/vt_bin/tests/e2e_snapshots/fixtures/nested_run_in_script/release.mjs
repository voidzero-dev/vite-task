import { execFileSync } from "node:child_process";

execFileSync("vt", ["run", "build"], { stdio: "inherit" });
