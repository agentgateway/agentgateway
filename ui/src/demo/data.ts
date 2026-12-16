import type { GatewayConfig } from '@/types';

export const demoConfig: GatewayConfig = {
	config: {
		database: { url: 'sqlite://demo.db' },
		logging: { database: { url: 'sqlite://demo.db' } }
	},
	llm: {
		port: 4000,
		providers: [
			{ name: 'platform-openai', provider: 'openai', params: { apiKey: '$OPENAI_API_KEY' } },
			{
				name: 'platform-anthropic',
				provider: 'anthropic',
				params: { apiKey: '$ANTHROPIC_API_KEY' }
			}
		],
		models: [
			{
				name: 'demo-chat',
				provider: { reference: 'platform-openai' },
				params: { model: 'gpt-4o-mini' }
			},
			{
				name: 'research',
				provider: { reference: 'platform-anthropic' },
				params: { model: 'claude-haiku-4-5' }
			},
			{
				name: 'embeddings',
				provider: { reference: 'platform-openai' },
				params: { model: 'text-embedding-3-small' }
			}
		],
		virtualModels: [
			{
				name: 'support-assistant',
				routing: {
					failover: {
						targets: [
							{ model: 'demo-chat', priority: 0 },
							{ model: 'research', priority: 1 }
						]
					}
				}
			}
		],
		policies: {
			cors: {
				allowOrigins: ['https://support.example.com'],
				allowMethods: ['GET', 'POST'],
				allowHeaders: ['content-type']
			},
			apiKey: {
				mode: 'strict',
				location: { header: { name: 'authorization', prefix: 'Bearer ' } },
				keys: [
					{
						budgets: [
							{
								name: 'monthly-support',
								limit: { unit: 'USD', amount: 50 },
								window: { rolling: '30d' },
								onBudgetExceeded: 'Block'
							}
						],
						key: 'demo-support-only',
						metadata: { name: 'Support console', owner: 'support' }
					},
					{ key: 'demo-search-only', metadata: { name: 'Knowledge search', owner: 'platform' } }
				]
			}
		}
	},
	mcp: {
		port: 3000,
		targets: [
			{ name: 'docs', mcp: { host: 'https://docs.example.com/mcp' } },
			{ name: 'tickets', mcp: { host: 'https://support.example.com/mcp' } }
		],
		policies: {
			cors: {
				allowOrigins: ['https://support.example.com'],
				allowMethods: ['GET', 'POST'],
				exposeHeaders: ['Mcp-Session-Id']
			}
		}
	},
	gateways: { public: { port: 8080 }, internal: { port: 8081 } },
	routes: [
		{
			name: 'support-api',
			gateways: 'public',
			hostnames: ['support.example.com'],
			matches: [{ path: { pathPrefix: '/api' } }],
			backends: [{ host: 'support.example.com:9000' }]
		},
		{
			name: 'knowledge-search',
			gateways: 'internal',
			matches: [{ path: { pathPrefix: '/search' } }],
			backends: [{ host: 'search.example.com:9001' }]
		}
	]
};
