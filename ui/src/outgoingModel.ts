import type { LlmModel, LlmProvider } from '@/types';

type OutgoingModelSource = { kind: 'fixed' | 'expression'; value: string } | null;

/** The upstream model a model sends, inheriting from its shared provider when it sets none. */
export function outgoingModel(model: LlmModel, providers: LlmProvider[] = []): OutgoingModelSource {
	const reference =
		typeof model.provider === 'object' && 'reference' in model.provider
			? model.provider.reference
			: null;
	const shared = reference ? providers.find(provider => provider.name === reference) : undefined;
	// The gateway applies overrides after params.model, then the transformation, so an expression wins.
	const expression = model.transformation?.model ?? shared?.defaults?.transformation?.model;
	const override = model.overrides?.model ?? shared?.defaults?.overrides?.model;
	const fixed =
		(typeof override === 'string' ? override : undefined) ??
		model.params?.model ??
		shared?.params?.model;
	const candidates: OutgoingModelSource[] = [
		expression ? { kind: 'expression', value: expression } : null,
		fixed ? { kind: 'fixed', value: fixed } : null
	];
	return candidates.find(Boolean) ?? null;
}
