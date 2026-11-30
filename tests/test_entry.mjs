// Independent behavior fixtures cover the launch contract when vendor assets are absent.
// With --source-stdin, Python supplies functions extracted from the locally verified
// official bundle. Vendor source is never embedded in this repository or its source zip.
import assert from 'node:assert/strict';
import vm from 'node:vm';
import fs from 'node:fs';

const APP = 'SYNO.SDS.DSCloudSync.Instance';
const fixtureInit = function () {
  const query = SYNO.SDS.urlDecode(location.search.slice(1));
  const name = query.launchApp;
  const rewrite = SYNO.SDS.Session.rewriteApp;
  SYNO.SDS.initFramework();
  const config = SYNO.SDS.Config.FnMap[name]?.config;
  const standalone = config && (config.type === 'standalone' || config.allowStandalone === true || config.type === 'url' || config.type === 'legacy');
  SYNO.SDS.SocketInst = new SYNO.SDS.Socket({ standaloneMode: !!standalone || !!rewrite });
  if (standalone) {
    if (SYNO.SDS.StatusNotifier.isAppEnabled(name)) SYNO.SDS.initStandaloneDesktop(name, query.launchParam, config);
    else window.location = '/';
  } else if (rewrite) {
    if (!SYNO.SDS.StatusNotifier.isAppEnabled(rewrite)) {
      SYNO.SDS.Utils.Logout.action(true);
      return;
    }
    SYNO.SDS.Session.rewrite_mode = true;
    SYNO.SDS.initStandaloneDesktop(rewrite, query.launchParam, SYNO.SDS.Config.FnMap[rewrite]?.config);
  } else if (SYNO.SDS.StatusNotifier.isAppEnabled('SYNO.Desktop')) {
    SYNO.SDS.initDesktop(name);
    if (SYNO.SDS.StatusNotifier.isAppEnabled(name)) SYNO.SDS.AppLaunch(name, query.launchParam);
  }
};
const fixtureStandalone = function (name, params, config) {
  if (config?.pureEnv) {
    SYNO.SDS.Desktop = SYNO.SDS.CreatePureDesktop();
  } else {
    SYNO.SDS.Desktop = SYNO.SDS.CreateStandaloneDesktop();
    SYNO.SDS.WindowMgr.setContainerEl(SYNO.SDS.Desktop.getElement());
  }
  SYNO.SDS.Session.standalone = true;
  SYNO.SDS.Session.standaloneAppName = name;
  SYNO.SDS.AppLaunch(name, params);
  window.onbeforeunload = SYNO.SDS.onBeforeUnload;
  SYNO.SDS.DestroyLoginInstance();
};

let functions = { init: fixtureInit.toString(), standalone: fixtureStandalone.toString(), source: 'independent behavior fixture' };
if (process.argv.includes('--source-stdin')) functions = JSON.parse(fs.readFileSync(0, 'utf8'));

function run({ enabled = true, allow, query = `?launchApp=${APP}`, rewrite } = {}) {
  const calls = { desktop: 0, standalone: 0, pure: 0, launched: [], redirects: [], destroyed: 0, framework: 0, socket: null, logout: false };
  const config = { type: 'app', appWindow: 'SYNO.SDS.DSCloudSync.View.MainWindow' };
  if (allow !== undefined) config.allowStandalone = allow;
  const SDS = {
    Session: { isPublic: false, rewriteApp: rewrite },
    Config: { FnMap: { [APP]: { config } } },
    urlDecode: (query) => Object.fromEntries(new URLSearchParams(query)),
    uuid: () => 'test-id', isDefined: (value) => value !== undefined,
    initFramework: () => calls.framework++,
    StatusNotifier: { isAppEnabled: (name) => name === 'SYNO.Desktop' || (enabled && name === APP), fireEvent: () => {} },
    Socket: function (options) { calls.socket = options; },
    initDesktop: () => calls.desktop++,
    CreateStandaloneDesktop: () => { calls.standalone++; return { getElement: () => ({}) }; },
    CreatePureDesktop: () => { calls.pure++; return {}; },
    WindowMgr: { setContainerEl: () => {} },
    AppLaunch: (name, params) => calls.launched.push({ name, params }),
    DestroyLoginInstance: () => calls.destroyed++,
    onBeforeUnload: () => {},
    _BackgroundTaskMgr: function () {}, _UploadBackgroundTaskMgr: function () {},
    _MailBackgroundTaskMgr: function () {}, _NotifyMgr: function () {},
    UserSettings: { getProperty: () => false }, ActionPrivilege: { AllowList: [] },
    Utils: { Logout: { action: () => { calls.logout = true; } } },
  };
  const window = { alert: () => {} };
  Object.defineProperty(window, 'location', { set: (value) => calls.redirects.push(value), get: () => ({}) });
  const context = vm.createContext({
    SYNO: { SDS, API: { Request: () => {} }, Debug: () => {} },
    location: { search: query }, window, URLSearchParams,
    _S: (name) => name === 'isLogined' ? true : SDS.Session[name] ?? false,
    _JSLIBSTR: () => 'permission denied',
  });
  vm.runInContext(`SYNO.SDS.initStandaloneDesktop=(${functions.standalone});SYNO.SDS.init=(${functions.init});`, context, { timeout: 1000 });
  vm.runInContext('SYNO.SDS.init()', context, { timeout: 1000 });
  return { calls, session: SDS.Session };
}

let result = run({ allow: true });
assert.equal(result.calls.desktop, 0);
assert.equal(result.calls.standalone, 1);
assert.equal(result.calls.launched.length, 1);
assert.equal(result.calls.launched[0].name, APP);
assert.equal(result.calls.socket.standaloneMode, true);
assert.equal(result.session.standalone, true);
assert.equal(result.session.standaloneAppName, APP);
assert.equal(result.calls.destroyed, 1);
result = run();
assert.equal(result.calls.desktop, 1, 'original app config follows the regular desktop branch');
assert.equal(result.calls.standalone, 0);
assert.equal(result.calls.launched[0].name, APP);
result = run({ allow: false });
assert.equal(result.calls.desktop, 1);
assert.equal(result.calls.standalone, 0);
result = run({ allow: true, query: '' });
assert.equal(result.calls.desktop, 1, 'a server-local launchApp value alone is absent from location.search');
assert.equal(result.calls.launched.length, 0);
result = run({ query: '', rewrite: APP });
assert.equal(result.calls.desktop, 0);
assert.equal(result.calls.standalone, 1);
assert.equal(result.session.rewrite_mode, true);
result = run({ allow: true, enabled: false });
assert.equal(result.calls.desktop, 0);
assert.equal(result.calls.standalone, 0);
assert.equal(result.calls.launched.length, 0);
assert.deepEqual(result.calls.redirects, ['/']);
result = run({ query: '', rewrite: APP, enabled: false });
assert.equal(result.calls.logout, true);
assert.equal(result.calls.launched.length, 0);
console.log(`entry branch tests passed: ${functions.source}`);
