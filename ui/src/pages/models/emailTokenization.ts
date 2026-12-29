import type { LlmGuardrail } from '@/types';

export function setEmailTokenization(
	guardrails: LlmGuardrail | null | undefined,
	email: boolean | undefined
): LlmGuardrail | undefined {
	const next = { ...guardrails };
	const tokenization = { ...next.tokenization };
	if (email === undefined) delete tokenization.email;
	else tokenization.email = email;
	if (Object.keys(tokenization).length) next.tokenization = tokenization;
	else delete next.tokenization;
	return Object.keys(next).length ? next : undefined;
}
