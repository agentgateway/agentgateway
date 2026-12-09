import { createContext, type ReactNode, useCallback, useContext, useEffect, useState } from 'react';

import schemaZhCN from '@/locales/zh-CN.schema.json';
import zhCN from '@/locales/zh-CN.ui.json';
import { applyMonacoLocale } from '@/monacoLocale';

export const localeOptions = [
	{ value: 'en', label: 'English' },
	{ value: 'zh-CN', label: '简体中文' }
] as const;

type Locale = (typeof localeOptions)[number]['value'];
export type Translate = (message: string, values?: Record<string, unknown>) => string;

const chinese: Readonly<Record<string, string>> = { ...schemaZhCN, ...zhCN };

const storageKey = 'agentgateway.ui.locale';
const LocaleContext = createContext<{
	locale: Locale;
	setLocale: (value: string) => void;
	t: Translate;
}>({ locale: 'en', setLocale: () => {}, t: message => message });

export function useLocale() {
	return useContext(LocaleContext);
}

export function storedLocale(): Locale {
	const stored = localStorage.getItem(storageKey);
	return localeOptions.find(option => option.value === stored)?.value ?? 'en';
}

export function translate(locale: string, message: string, values?: Record<string, unknown>) {
	const template =
		locale === 'zh-CN' && Object.hasOwn(chinese, message) ? chinese[message] : message;
	return values
		? template.replace(/\{(\w+)\}/g, (match, name) =>
				Object.hasOwn(values, name) ? String(values[name]) : match
			)
		: template;
}

export function LocaleProvider({ children }: { children: ReactNode }) {
	const [locale, setLocale] = useState(storedLocale);
	useEffect(() => {
		document.documentElement.lang = locale;
		localStorage.setItem(storageKey, locale);
		applyMonacoLocale(locale);
	}, [locale]);
	const t = useCallback<Translate>(
		(message, values) => translate(locale, message, values),
		[locale]
	);
	return (
		<LocaleContext.Provider
			value={{
				locale,
				setLocale: value => {
					const option = localeOptions.find(option => option.value === value);
					if (option) setLocale(option.value);
				},
				t
			}}
		>
			{children}
		</LocaleContext.Provider>
	);
}
