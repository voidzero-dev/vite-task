import { writeFileSync } from 'node:fs';

// An ELF header for this machine that declares no program headers, so there
// is nothing to load.
const header = Buffer.alloc(64);
header.write('\x7fELF\x02\x01\x01', 'latin1');
header.writeUInt16LE(3, 16); // e_type: ET_DYN
header.writeUInt16LE(process.arch === 'arm64' ? 183 : 62, 18); // e_machine
header.writeUInt32LE(1, 20); // e_version
header.writeBigUInt64LE(64n, 32); // e_phoff
header.writeUInt16LE(64, 52); // e_ehsize
header.writeUInt16LE(56, 54); // e_phentsize

writeFileSync('program', header, { mode: 0o755 });
