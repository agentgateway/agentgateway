import dayjs from 'dayjs';
import i18n from 'i18next';
import { initReactI18next, useTranslation } from 'react-i18next';

import en from '@/locales/en';
import type { SchemaLocaleBundle } from '@/locales/zh-CN.schema';

export const languageStorageKey = 'agentgateway.language';
export const supportedLanguages = ['en', 'zh-CN'] as const;
export type AppLanguage = (typeof supportedLanguages)[number];
export type SchemaCatalogKind = keyof SchemaLocaleBundle;

export type TranslationParams = Record<string, string | number | boolean | null | undefined>;

const loadingLanguages = new Map<AppLanguage, Promise<void>>();
const extraLocaleLoaders = new Set<(language: AppLanguage) => Promise<void>>();

export function registerLocaleLoader(loader: (language: AppLanguage) => Promise<void>) {
	extraLocaleLoaders.add(loader);
}

const knownBackendErrorKeys: Readonly<Record<string, string>> = {
	'edited YAML does not round-trip to the requested value': 'errors.yamlRoundTripMismatch'
};

export function normalizeLanguage(value: string | null | undefined): AppLanguage | undefined {
	if (!value) return undefined;
	const normalized = value.replace('_', '-').toLowerCase();
	if (normalized === 'zh' || normalized.startsWith('zh-cn') || normalized.startsWith('zh-hans')) {
		return 'zh-CN';
	}
	if (normalized.startsWith('en')) return 'en';
	return undefined;
}

export function initialLanguage(): AppLanguage {
	if (typeof window === 'undefined') return 'en';
	const urlLanguage = new URLSearchParams(window.location.search).get('lang');
	const storedLanguage = window.localStorage.getItem(languageStorageKey);
	const browserLanguages =
		typeof navigator !== 'undefined'
			? [...(navigator.languages ?? []), navigator.language].map(normalizeLanguage).find(Boolean)
			: undefined;
	return (
		normalizeLanguage(urlLanguage) ?? normalizeLanguage(storedLanguage) ?? browserLanguages ?? 'en'
	);
}

void i18n.use(initReactI18next).init({
	resources: { en },
	lng: 'en',
	fallbackLng: 'en',
	supportedLngs: supportedLanguages,
	interpolation: { escapeValue: false },
	returnNull: false
});

export async function ensureLanguageLoaded(language: AppLanguage): Promise<void> {
	if (language === 'en') return;
	if (
		i18n.hasResourceBundle(language, 'translation') &&
		i18n.hasResourceBundle(language, 'schema')
	) {
		return;
	}
	const inflight = loadingLanguages.get(language);
	if (inflight) return inflight;
	const task = (async () => {
		if (language === 'zh-CN') {
			const [uiModule, schemaModule] = await Promise.all([
				import('@/locales/zh-CN'),
				import('@/locales/zh-CN.schema'),
				import('dayjs/locale/zh-cn'),
				...Array.from(extraLocaleLoaders, loader => loader(language))
			]);
			i18n.addResourceBundle('zh-CN', 'translation', uiModule.default.translation, true, true);
			i18n.addResourceBundle('zh-CN', 'schema', schemaModule.default, true, true);
		}
	})().finally(() => {
		loadingLanguages.delete(language);
	});
	loadingLanguages.set(language, task);
	return task;
}

function applyDocumentLanguage(language: AppLanguage) {
	if (typeof document !== 'undefined') {
		document.documentElement.lang = language;
	}
	dayjs.locale(language === 'zh-CN' ? 'zh-cn' : 'en');
}

export async function initI18n(): Promise<AppLanguage> {
	const language = initialLanguage();
	await ensureLanguageLoaded(language);
	applyDocumentLanguage(language);
	if (i18n.language !== language) {
		await i18n.changeLanguage(language);
	}
	return language;
}

export function currentLanguage(): AppLanguage {
	return normalizeLanguage(i18n.resolvedLanguage ?? i18n.language) ?? 'en';
}

export async function setLanguage(language: AppLanguage): Promise<void> {
	await ensureLanguageLoaded(language);
	if (typeof window !== 'undefined') {
		window.localStorage.setItem(languageStorageKey, language);
		const url = new URL(window.location.href);
		url.searchParams.set('lang', language);
		window.history.replaceState(window.history.state, '', url);
	}
	applyDocumentLanguage(language);
	await i18n.changeLanguage(language);
}

export function useAppLanguage(): AppLanguage {
	useTranslation();
	return currentLanguage();
}

/**
 * Translate a semantic resource key using named placeholders and CLDR plural rules.
 * Route components wrapped by `localizedRoute` subscribe to language changes so
 * plain helper modules update cleanly without remounting page state.
 */
export function tr(key: string, params?: TranslationParams): string {
	const translated = i18n.t(key, {
		...(params ?? {}),
		defaultValue: key
	});
	return typeof translated === 'string' ? translated : key;
}

/** Translate a schema description by its canonical RFC 6901 JSON Pointer. */
export function translateSchemaPointer(
	kind: SchemaCatalogKind,
	pointer: string | undefined,
	fallback?: string,
	language: AppLanguage = currentLanguage()
): string | undefined {
	if (!pointer || language === 'en') return fallback;
	const bundle = i18n.getResourceBundle(language, 'schema') as
		| Partial<SchemaLocaleBundle>
		| undefined;
	const localized = bundle?.[kind]?.[pointer];
	return typeof localized === 'string' && localized.length > 0 ? localized : fallback;
}

/** Translate known backend error strings while preserving unknown errors verbatim. */
export function translateBackendError(message: string): string {
	const trimmed = message.trim();
	const key = knownBackendErrorKeys[trimmed];
	return key ? tr(key) : message;
}

export default i18n;
