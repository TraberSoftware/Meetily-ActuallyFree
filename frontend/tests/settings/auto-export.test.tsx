import React from 'react';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import { afterEach, beforeEach, expect, mock, test } from 'bun:test';
import { emit } from '@tauri-apps/api/event';
import { clearMocks, mockIPC } from '@tauri-apps/api/mocks';
import { AUTO_EXPORT_CHANGED, type AutoExportSettings as Settings } from '../../src/lib/auto-export';
import { I18nProvider, LOCALE_STORAGE_KEY, setCurrentLocale, type Locale } from '../../src/i18n';

const dialogWrap = ({ children }: { children?: React.ReactNode }) => <>{children}</>;
const dialogRoot = ({ open, children }: { open: boolean; children?: React.ReactNode }) => open ? <>{children}</> : null;
mock.module('@/components/ui/dialog', () => ({
  Dialog: dialogRoot,
  DialogContent: dialogWrap,
  DialogDescription: ({ children }: { children?: React.ReactNode }) => <p>{children}</p>,
  DialogFooter: dialogWrap,
  DialogHeader: dialogWrap,
  DialogTitle: ({ children }: { children?: React.ReactNode }) => <h2>{children}</h2>,
}));
const { AutoExportSettings } = await import('../../src/components/AutoExportSettings');

let tree: ReactTestRenderer;
let saved: Settings;
let selected: { id: string; folder: string } | null;
let reject: string | undefined;
let changes: unknown[];
let retries: number;
let regenerations: unknown[];
let claims: unknown[];
let queue: unknown[];
let saving: Promise<void> | undefined;

beforeEach(() => {
  Object.defineProperty(globalThis, 'window', {
    configurable: true, value: Object.assign(new EventTarget(), { crypto: globalThis.crypto }),
  });
  reject = undefined;
  selected = null;
  changes = [];
  retries = 0;
  regenerations = [];
  claims = [];
  queue = [];
  saving = undefined;
  saved = {
    version: 0, enabled: false, folder: null, format: 'markdown', pattern: '{date} {time} {title}',
    exportAfterSummary: true, includeTranscriptions: false,
    pending: 0, failed: 0, failure: null, failedMeeting: null, failedFile: null,
  };
  mockIPC((cmd, args) => {
    if (cmd === 'api_regenerate_auto_exports') {
      regenerations.push(args);
      if (cmd === reject) throw new Error('private address');
      return;
    }
    if (cmd === reject) throw new Error('private address');
    if (cmd === 'api_next_auto_export') {
      claims.push(args);
      return queue.shift() ?? { state: 'idle' };
    }
    if (cmd === 'api_get_auto_export') return { ...saved };
    if (cmd === 'api_select_auto_export_folder') return selected;
    if (cmd === 'api_retry_auto_exports') {
      retries++;
      saved = { ...saved, failed: 0, pending: 1 };
      return;
    }
    if (cmd !== 'api_save_auto_export') throw new Error(cmd);
    const { change } = args as { change: Partial<Settings> & { enabled: boolean; selection?: string } };
    changes.push(change);
    if (change.enabled && saving) return saving;
    saved = {
      ...saved, version: saved.version + 1, enabled: change.enabled,
      folder: !change.enabled ? null : change.selection ? selected!.folder : saved.folder,
      pattern: change.pattern ?? saved.pattern, format: change.format ?? saved.format,
      exportAfterSummary: change.exportAfterSummary ?? saved.exportAfterSummary,
      includeTranscriptions: change.includeTranscriptions ?? saved.includeTranscriptions,
      pending: 0, failed: 0,
    };
  }, { shouldMockEvents: true });
});

afterEach(async () => {
  await act(async () => { tree.unmount(); });
  clearMocks();
  setCurrentLocale('en');
  Reflect.deleteProperty(globalThis, 'window');
});

const mount = () => act(async () => { tree = create(<AutoExportSettings />); });
const switchWindow = (locale: Locale) => act(() => {
  window.dispatchEvent(Object.assign(new Event('storage'), { key: LOCALE_STORAGE_KEY, newValue: locale }));
});
const content = () => JSON.stringify(tree.toJSON());
const input = () => tree.root.findAllByType('input').find(item => item.props['aria-describedby'] === 'auto-export-help auto-export-example')!.props;
const settingSwitch = (label: string) => {
  const node = tree.root.findAllByType('button').find(item => item.props['aria-label'] === label);
  if (!node) throw new Error(`Missing switch ${label}`);
  return { checked: node.props['aria-checked'], onClick: node.props.onClick };
};
const toggleSwitch = (label: string) => act(() => {
  settingSwitch(label).onClick({ isPropagationStopped: () => false, stopPropagation: () => {} });
});
const checkbox = () => tree.root.findAllByType('input').find(item => item.props.id === 'auto-export-regenerate-backup')!.props;
const button = (label: string) => {
  const node = tree.root.findAllByType('button').find(item => item.children.includes(label));
  if (!node) throw new Error(`Missing ${label}`);
  return node.props;
};
const click = (label: string) => act(async () => {
  expect(button(label).disabled).toBeFalsy();
  await button(label).onClick();
});
const edit = (value: string) => act(() => { input().onChange({ target: { value } }); });
const refresh = () => act(async () => { await emit(AUTO_EXPORT_CHANGED); });

test('choosing a folder, cancelling and editing settings require explicit consent before any save', async () => {
  await mount();
  const enable = 'Turn on automatic export';
  expect(button(enable).disabled).toBe(true);
  expect(content()).toContain('unencrypted');
  await click('Choose folder');
  expect(button(enable).disabled).toBe(true);
  selected = { id: 'picker-token', folder: 'C:/synthetic/export' };
  await click('Choose folder');
  expect(content()).toContain(selected.folder);
  for (const pattern of ['', '../escape', 'D:\\path', '{date}{date}', '{ext}', '漢'.repeat(33)]) {
    edit(pattern);
    expect(input()['aria-invalid']).toBe(true);
    expect(button(enable).disabled).toBe(true);
  }
  edit('Notes {date} {time} {title} Final');
  const select = tree.root.findByType('select');
  expect(select.findAllByType('option').map(option => option.props.value))
    .toEqual(['markdown', 'pdf', 'docx', 'txt', 'json']);
  act(() => { select.props.onChange({ target: { value: 'docx' } }); });
  expect(content()).toContain('Notes 2026-09-14 14-30-00 Design review Final~1a2b3c4d5e6f.docx');
  expect(changes).toEqual([]);
  await click(enable);
  expect(changes).toEqual([{
    version: 0, enabled: true, selection: 'picker-token', format: 'docx', pattern: 'Notes {date} {time} {title} Final',
    exportAfterSummary: true, includeTranscriptions: false,
  }]);
  expect(button('Save changes').disabled).toBe(true);
  edit('Invalid / filename');
  await click('Turn off');
  expect(changes.at(-1)).toEqual({ version: 1, enabled: false });
  expect(content()).toContain('No folder selected');
});

test('filename previews support one short ID token without a duplicate suffix', async () => {
  saved = { ...saved, enabled: true, folder: 'C:/synthetic' };
  await mount();
  edit('Meeting {id} {title}');
  expect(content()).toContain('Meeting 1a2b3c4d5e6f Design review.md');
  expect(content()).not.toContain('Design review~1a2b3c4d5e6f');
  for (const pattern of ['{id}{id}', '{date}{date}', '{time}{time}', '{title}{title}']) {
    edit(pattern);
    expect(input()['aria-invalid']).toBe(true);
  }
  edit('Meeting {title}');
  expect(content()).toContain('Meeting Design review~1a2b3c4d5e6f.md');
});

test('summary and transcript switches use defaults and explicit save or discard drafts', async () => {
  const legacy: Partial<Settings> = { ...saved, enabled: true, folder: 'C:/synthetic' };
  delete legacy.exportAfterSummary;
  delete legacy.includeTranscriptions;
  saved = legacy as Settings;
  await mount();
  expect(settingSwitch('Export after summary').checked).toBe(true);
  expect(settingSwitch('Include transcriptions').checked).toBe(false);

  toggleSwitch('Export after summary');
  toggleSwitch('Include transcriptions');
  expect(button('Save changes').disabled).toBe(false);
  await click('Discard changes');
  expect(settingSwitch('Export after summary').checked).toBe(true);
  expect(settingSwitch('Include transcriptions').checked).toBe(false);
  expect(changes).toEqual([]);

  toggleSwitch('Export after summary');
  toggleSwitch('Include transcriptions');
  await click('Save changes');
  expect(changes).toHaveLength(1);
  expect(changes[0]).toMatchObject({
    enabled: true, version: 0, exportAfterSummary: false, includeTranscriptions: true,
  });
});

test('regeneration requires confirmation, supports backup, cancel and safe IPC failure', async () => {
  saved = { ...saved, enabled: true, folder: 'C:/synthetic' };
  await mount();
  await click('Regenerate exported files');
  expect(content()).toContain('Existing exported files will be removed or replaced');
  expect(regenerations).toEqual([]);
  await click('Cancel');
  expect(regenerations).toEqual([]);

  await click('Regenerate exported files');
  act(() => { checkbox().onChange({ target: { checked: true } }); });
  await click('Regenerate files');
  expect(regenerations).toEqual([{ backup: true }]);

  reject = 'api_regenerate_auto_exports';
  await click('Regenerate exported files');
  await click('Regenerate files');
  expect(regenerations).toEqual([{ backup: true }, { backup: false }]);
  expect(content()).toContain('Could not regenerate exported files');
  expect(content()).not.toContain('private address');
});

test('status events keep an unsaved draft, identify conflicts, and retry only on request', async () => {
  saved = { ...saved, enabled: true, folder: 'C:/synthetic' };
  await mount();
  edit('Custom {date}');
  saved = { ...saved, failed: 1, failure: 'conflict', failedFile: 'my-export.md', failedMeeting: 'Meeting' };
  await refresh();
  expect(input().value).toBe('Custom {date}');
  expect(content()).toContain('my-export.md');
  expect(content()).toContain('Move it aside');
  expect(button('Retry exports').disabled).toBe(true);
  expect(retries).toBe(0);
  edit(saved.pattern);
  await click('Retry exports');
  expect(retries).toBe(1);
  expect(content()).toContain('1 pending');
  saved = { ...saved, pending: 0 };
  await refresh();
  expect(content()).toContain('No pending exports');
  selected = { id: 'replacement', folder: 'C:/new' };
  await click('Change folder');
  expect(content()).toContain('Until you save:');
  selected = null;
  await click('Change folder');
  expect(content()).toContain('C:/new');
  await click('Discard changes');
  expect(content()).not.toContain('C:/new');
  expect(content()).toContain('C:/synthetic');
  expect(button('Save changes').disabled).toBe(true);
  expect(changes).toEqual([]);
});

test('language switches preserve folder consent, executable pattern fields and failure recovery', async () => {
  selected = { id: 'picker-token', folder: 'C:/synthetic/导出 {title}' };
  await act(async () => { tree = create(<I18nProvider><AutoExportSettings /></I18nProvider>); });
  await click('Choose folder');
  const pattern = '会议 {date} {time} {title}';
  edit(pattern);
  act(() => { tree.root.findByType('select').props.onChange({ target: { value: 'pdf' } }); });
  switchWindow('zh-CN');
  expect(content()).toContain('文件包含说话人姓名，并且未加密');
  expect(content()).toContain('正在写入的文件仍可能完成');
  expect(content()).toContain('对于中文等其他文字，请选择 Markdown 或 Word');
  expect(content()).toContain('使用 {date}、{time}、{title} 和 {id}');
  expect(content()).toContain(selected.folder);
  expect(content()).toContain('会议 2026-09-14 14-30-00 Design review~1a2b3c4d5e6f.pdf');
  switchWindow('en');
  switchWindow('zh-CN');
  expect(input().value).toBe(pattern);
  expect(changes).toEqual([]);
  await click('开启自动导出');
  expect(changes).toEqual([{
    enabled: true, version: 0, selection: selected.id, format: 'pdf', pattern,
    exportAfterSummary: true, includeTranscriptions: false,
  }]);

  saved = { ...saved, failed: 1, failure: 'conflict', failedFile: 'Fixture {title}.pdf' };
  await refresh();
  expect(content()).toContain('你的副本保持不变');
  expect(content()).toContain(saved.failedFile!);
  switchWindow('en');
  expect(content()).toContain('Move it aside');
  switchWindow('zh-CN');
  expect(retries).toBe(0);
  reject = 'api_save_auto_export';
  await click('关闭');
  expect(content()).toContain('可能仍处于开启状态');
  expect(content()).not.toContain('private address');
  expect(saved.enabled).toBe(true);
  switchWindow('en');
  expect(content()).toContain('It may still be on');
  await click('Retry exports');
  expect(retries).toBe(1);
});

test('unverified settings and failed disable are visible and never report a successful switch', async () => {
  saved = { ...saved, enabled: true, folder: 'C:/chosen' };
  reject = 'api_get_auto_export';
  await mount();
  expect(content()).toContain('Could not verify');
  expect(content()).not.toContain('Turn on automatic export');
  reject = 'api_save_auto_export';
  await click('Reload settings');
  await click('Turn off');
  expect(content()).toContain('It may still be on');
  expect(content()).not.toContain('private address');
  expect(saved.enabled).toBe(true);
  expect(changes).toEqual([]);
  reject = undefined;
  await click('Turn off');
  expect(saved.enabled).toBe(false);
  expect(content()).not.toContain('It may still be on');
});

test('Turn off remains available during a folder probe and ignores its late rejection', async () => {
  saved = { ...saved, enabled: true, folder: 'C:/original' };
  selected = { id: 'second', folder: 'C:/slow' };
  await mount();
  expect(content()).toContain('A write already in progress can still finish');
  await click('Change folder');
  let rejectSave!: () => void;
  saving = new Promise((_, reject) => { rejectSave = () => reject('selection'); });
  let reply!: Promise<void>;
  await act(async () => { reply = button('Save changes').onClick(); });
  expect(button('Save changes').disabled).toBe(true);
  await click('Turn off');
  expect(saved.enabled).toBe(false);
  await act(async () => { rejectSave(); await reply; });
  expect(changes).toHaveLength(2);
  expect(changes[1]).toEqual({ enabled: false, version: 0 });
  expect(content()).toContain('No folder selected');
  expect(content()).not.toContain('Could not save changes');
});

test('the main listener drains on native saves, offers recovery and stops on unmount', async () => {
  const routes: string[] = [];
  const router = { push: (href: string) => routes.push(href) };
  const notices: Array<{ description: string; action: { onClick: () => void } }> = [];
  mock.module('next/navigation', () => ({ useRouter: () => router }));
  mock.module('sonner', () => ({ toast: { error: (_message: string, options: typeof notices[number]) => notices.push(options) } }));
  const { AutoExportWorker } = await import('../../src/components/AutoExportWorker');
  await act(async () => { tree = create(<AutoExportWorker />); });
  expect(claims).toEqual([{ recover: true }]);
  queue.push({ state: 'failed', reason: 'write' });
  await refresh();
  expect(claims).toEqual([{ recover: true }, { recover: false }, { recover: false }]);
  expect(notices).toHaveLength(1);
  expect(notices[0].description).toContain('write access');
  notices[0].action.onClick();
  expect(routes).toEqual(['/settings?section=general#auto-export']);
  await act(async () => { window.dispatchEvent(new Event('focus')); });
  expect(claims.at(-1)).toEqual({ recover: true });
  await act(async () => { tree.unmount(); });
  window.dispatchEvent(new Event('focus'));
  expect(claims).toHaveLength(4);
});
