import type { FileOrInline } from '@/gateway-config';
import { isRecord } from '@/policies/policyUtils';

// A FileOrInline value: a literal string, or `{file: path}`.
export type SecretDraft = { mode: 'inline' | 'file'; value: string };

export function secretFrom(value: unknown): SecretDraft {
	if (isRecord(value) && typeof value.file === 'string') return { mode: 'file', value: value.file };
	return { mode: 'inline', value: typeof value === 'string' ? value : '' };
}

export function secretToValue(draft: SecretDraft): FileOrInline | undefined {
	if (!draft.value.trim()) return undefined;
	return draft.mode === 'file' ? { file: draft.value.trim() } : draft.value;
}
