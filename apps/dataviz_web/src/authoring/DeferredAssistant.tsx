import React from 'react';
import { AgentPanel } from './AgentPanel';
import { planAgentProposal } from './agent';
import './assistant.css';

export type DeferredAssistantProps = Omit<React.ComponentProps<typeof AgentPanel>, 'onPlan'> & {
  onPlan: (
    prompt: string,
    selection: Parameters<React.ComponentProps<typeof AgentPanel>['onPlan']>[1],
    localPlanner: typeof planAgentProposal,
  ) => boolean | Promise<boolean>;
};

export function DeferredAssistant({ onPlan, ...props }: DeferredAssistantProps): React.JSX.Element {
  return <AgentPanel {...props} onPlan={(prompt, selection) => onPlan(prompt, selection, planAgentProposal)} />;
}
