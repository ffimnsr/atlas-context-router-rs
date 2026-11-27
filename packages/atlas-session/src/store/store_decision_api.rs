use super::*;

impl SessionStore {
    pub fn search_decisions(
        &self,
        repo_root: &str,
        query: &str,
        session_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<DecisionSearchHit>> {
        search_decisions(&self.conn, repo_root, session_id, query, limit)
    }

    /// Return the most recently updated decision id for a session.
    pub fn latest_decision_id(&self, session_id: &str) -> Result<Option<String>> {
        super::decision_memory::latest_decision_id(&self.conn, session_id)
    }

    /// Replace the symbol links for one decision.
    pub fn replace_decision_symbol_links(
        &self,
        decision_id: &str,
        symbols: &[String],
    ) -> Result<()> {
        super::decision_memory::replace_decision_symbol_links(&self.conn, decision_id, symbols)
    }

    /// Add symbol links for one decision without removing existing links.
    pub fn add_decision_symbol_links(&self, decision_id: &str, symbols: &[String]) -> Result<()> {
        super::decision_memory::add_decision_symbol_links(&self.conn, decision_id, symbols)
    }

    /// Return decisions linked to one qualified symbol name.
    pub fn decisions_for_symbol(
        &self,
        repo_root: &str,
        qualified_name: &str,
        limit: usize,
    ) -> Result<Vec<DecisionRecord>> {
        super::decision_memory::decisions_for_symbol(&self.conn, repo_root, qualified_name, limit)
    }

    pub fn summarize_agent_memory(
        &self,
        session_id: &SessionId,
        agent_id: Option<&str>,
        merge_agent_partitions: bool,
    ) -> Result<AgentMemorySummary> {
        summarize_agent_memory(self, session_id, agent_id, merge_agent_partitions)
    }

    pub fn summarize_agent_memory_from_events(
        &self,
        events: Vec<SessionEventRow>,
        agent_id: Option<&str>,
        merge_agent_partitions: bool,
    ) -> Result<AgentMemorySummary> {
        summarize_agent_memory_from_events(events, agent_id, merge_agent_partitions)
    }

    // ── CM11: Cross-Session Intelligence ─────────────────────────────────────
}
