// Supply a ConPTY inside the restricted process. The sandbox runner uses pipes,
// so the foreground terminal exchanges input and output through per-run files.
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');

function follow(file, consume) {
  const fd = fs.openSync(file, 'r');
  const buffer = Buffer.alloc(65536);
  function drain() {
    let count;
    while ((count = fs.readSync(fd, buffer, 0, buffer.length, null)) > 0) {
      consume(buffer.subarray(0, count));
    }
  }
  const timer = setInterval(drain, 40);
  return () => { clearInterval(timer); drain(); fs.closeSync(fd); };
}

if (process.argv[2] === '--child') {
  const dir = process.env.LANXI_TICKET_CHANNEL;
  const pty = require(path.join(process.env.USERPROFILE, '.zcode/runtime/current/node_modules/node-pty'));
  const output = fs.openSync(path.join(dir, 'output'), 'a');
  const terminal = pty.spawn(process.argv[3], process.argv.slice(4), {
    cwd: process.cwd(), env: process.env, cols: 100, rows: 30,
  });
  terminal.onData(data => fs.writeSync(output, data));
  let pending = '';
  follow(path.join(dir, 'input'), bytes => {
    pending += bytes.toString('ascii');
    const lines = pending.split('\n');
    pending = lines.pop();
    for (const line of lines) {
      const frame = JSON.parse(line);
      if (frame.size) terminal.resize(...frame.size);
      else terminal.write(Buffer.from(frame.keys, 'base64').toString('utf8'));
    }
  });
  terminal.onExit(({ exitCode }) => { fs.closeSync(output); process.exit(exitCode); });
} else {
  const ticket = process.argv[2];
  const verify = process.argv[3] === '--check';
  if (!['A0', 'B0', 'C0'].includes(ticket) || (!verify && !process.stdin.isTTY)) {
    throw Error('Use a VS Code terminal with A0, B0, or C0.');
  }
  const state = path.resolve(__dirname, '../../../.local/lanxi-refactor-20261202/.runtime', ticket);
  fs.mkdirSync(state, {recursive: true});
  const dir = fs.mkdtempSync(path.join(state, 'terminal-'));
  const input = path.join(dir, 'input');
  const output = path.join(dir, 'output');
  const inputFd = fs.openSync(input, 'wx');
  fs.writeFileSync(output, '');
  let result = '';
  const finishOutput = follow(output, bytes => {
    if (verify) result += bytes.toString();
    else process.stdout.write(bytes);
  });
  const send = frame => fs.writeSync(inputFd, JSON.stringify(frame) + '\n');
  const keys = data => send({keys: Buffer.from(data).toString('base64')});
  const resize = () => send({size: [process.stdout.columns || 100, process.stdout.rows || 30]});
  resize();
  const args = ['-I', path.join(__dirname, 'run-ticket.py'), ticket];
  if (verify) { args.push('--terminal-check'); keys('input-check\r'); }
  else {
    process.stdin.setRawMode(true);
    process.stdin.on('data', keys);
    process.stdout.on('resize', resize);
  }
  const worker = spawn('python.exe', args, {
    stdio: 'inherit', env: {...process.env, LANXI_TICKET_CHANNEL: dir},
  });
  const timeout = verify ? setTimeout(() => worker.kill(), 15000) : null;
  worker.on('exit', code => {
    if (timeout) clearTimeout(timeout);
    if (!verify) process.stdin.setRawMode(false);
    fs.closeSync(inputFd);
    finishOutput();
    fs.unlinkSync(input);
    fs.unlinkSync(output);
    fs.rmdirSync(dir);
    if (verify && result.includes('PTY-CHECK-OK')) console.log(ticket + ': interactive input/output verified');
    process.exit(verify && !result.includes('PTY-CHECK-OK') ? 1 : (code ?? 1));
  });
}
