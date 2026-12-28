import type { LlmModel, LlmProvider } from '@/types';

type OutgoingModelSource = { kind: 'fixed' | 'expression'; value: string } | null;

/** The upstream model a model sends, inheriting from its shared provider when it sets none. */
export function outgoingModelSettings(model: LlmModel, providers: LlmProvider[] = []) {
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
	return { fixed, expression };
}

export function outgoingModel(model: LlmModel, providers: LlmProvider[] = []): OutgoingModelSource {
	const { fixed, expression } = outgoingModelSettings(model, providers);
	if (expression) return { kind: 'expression', value: expression };
	return fixed ? { kind: 'fixed', value: fixed } : null;
}
