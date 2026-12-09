import 'monaco-editor/nls/lang/zh-cn.js';

const nls = globalThis as typeof globalThis & {
	_VSCODE_NLS_MESSAGES?: string[];
	_VSCODE_NLS_LANGUAGE?: string;
};
const chinese = nls._VSCODE_NLS_MESSAGES;

export function applyMonacoLocale(locale: string) {
	nls._VSCODE_NLS_MESSAGES = locale === 'zh-CN' ? chinese : undefined;
	nls._VSCODE_NLS_LANGUAGE = locale === 'zh-CN' ? 'zh-cn' : undefined;
}
