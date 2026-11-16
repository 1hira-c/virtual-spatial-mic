// Development-only client for WebKitGTK's loopback inspector. No npm packages.
import { writeFile } from 'node:fs/promises';

export class WebKitInspector {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    this.consoleErrors = [];
    this.target = new Promise((resolve, reject) => {
      this.resolveTarget = resolve;
      this.rejectTarget = reject;
    });
    socket.addEventListener('message', event => this.message(JSON.parse(event.data)));
    socket.addEventListener('error', () => this.rejectTarget(new Error('WebKit inspector connection failed')));
  }
  static async connect(port) {
    const response = await fetch(`http://127.0.0.1:${port}/`, { signal: AbortSignal.timeout(3000) });
    const html = await response.text();
    if (!html.includes('Virtual Spatial Mic')) throw new Error('Inspector has no VSM target; use a debug build');
    const path = html.match(/\/socket\/\d+\/\d+\/WebPage/)?.[0];
    if (!path) throw new Error('VSM inspector target is missing');
    const inspector = new WebKitInspector(new WebSocket(`ws://127.0.0.1:${port}${path}`));
    await Promise.race([inspector.target, new Promise((_, reject) => {
      const timer = setTimeout(() => reject(new Error('WebKit target timed out')), 5000);
      timer.unref();
    })]);
    await inspector.call('Runtime.enable');
    await inspector.call('Console.enable');
    const title = await inspector.evaluate('document.title');
    if (title !== 'Virtual Spatial Mic') throw new Error(`Unexpected inspector page: ${title}`);
    return inspector;
  }
  message(message) {
    if (message.method === 'Target.targetCreated' && message.params.targetInfo.type === 'page') {
      this.targetId = message.params.targetInfo.targetId;
      this.resolveTarget();
    }
    if (message.method !== 'Target.dispatchMessageFromTarget') return;
    const inner = JSON.parse(message.params.message);
    if (inner.method === 'Console.messageAdded' && inner.params.message.level === 'error') {
      this.consoleErrors.push(inner.params.message.text);
    }
    const request = this.pending.get(inner.id);
    if (!request) return;
    this.pending.delete(inner.id);
    clearTimeout(request.timer);
    if (inner.error) request.reject(new Error(JSON.stringify(inner.error)));
    else request.resolve(inner.result);
  }
  call(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`WebKit command timed out: ${method}`));
      }, 20000);
      this.pending.set(id, { resolve, reject, timer });
      this.socket.send(JSON.stringify({ id, method: 'Target.sendMessageToTarget', params: {
        targetId: this.targetId, message: JSON.stringify({ id, method, params }),
      } }));
    });
  }
  async run(body) {
    const result = await this.call('Runtime.evaluate', {
      expression: `(async () => { try { return { ok:true, value:await (async () => { ${body}\n })() }; }
        catch (error) { return { ok:false, error:String(error?.message || error) + '\\n' + String(error?.stack || '') }; } })()`, emulateUserGesture: true,
    });
    if (result.wasThrown) throw new Error(result.result.description);
    const resolved = await this.call('Runtime.awaitPromise', {
      promiseObjectId: result.result.objectId, returnByValue: true,
    });
    if (resolved.wasThrown) throw new Error(resolved.result.description ?? JSON.stringify(resolved.result));
    const value = resolved.result.value;
    if (!value.ok) throw new Error(value.error);
    return value.value;
  }
  evaluate(expression) { return this.run(`return (${expression});`); }
  invoke(command, args = {}) {
    return this.evaluate(`window.__TAURI__.core.invoke(${JSON.stringify(command)}, ${JSON.stringify(args)})`);
  }
  click(id) {
    return this.run(`const element = document.getElementById(${JSON.stringify(id)});
      if (!element || element.disabled || !element.getClientRects().length) throw new Error('Control unavailable: ${id}');
      element.scrollIntoView({block:'center'}); element.click(); return true;`);
  }
  async snapshot(path) {
    const size = await this.evaluate('({width:innerWidth,height:innerHeight})');
    const result = await this.call('Page.snapshotRect', { x: 0, y: 0, ...size, coordinateSystem: 'Viewport' });
    await writeFile(path, Buffer.from(result.dataURL.split(',')[1], 'base64'));
    return size;
  }
  close() {
    this.socket.close();
    for (const request of this.pending.values()) clearTimeout(request.timer);
    this.pending.clear();
  }
}
