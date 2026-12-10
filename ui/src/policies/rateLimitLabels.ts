// The schema fields are token-bucket terms; name them after what the limit counts.
export function rateLimitFieldLabels(type: string) {
	if (type === 'tokens') {
		return {
			max: 'Max tokens (burst)',
			maxHelp: 'Most LLM tokens that can be used at once before the limit applies.',
			perFill: 'Tokens per fill',
			perFillHelp: 'LLM tokens allowed again every fill interval.'
		};
	}
	return {
		max: 'Max requests (burst)',
		maxHelp: 'Most requests allowed at once before the limit applies.',
		perFill: 'Requests per fill',
		perFillHelp: 'Requests allowed again every fill interval.'
	};
}
