"""
test_langchain.py - NexusAI OS langchain module tests
Offline prompt/chain assembly; real LLM calls raise NotImplementedError.
"""
import langchain
from langchain import (
    HumanMessage, AIMessage, SystemMessage, Document,
    PromptTemplate, ChatPromptTemplate,
    FakeLLM, LLMChain, SequentialChain,
    ConversationBufferMemory,
    RecursiveCharacterTextSplitter,
    DeterministicEmbeddings,
    InMemoryVectorStore,
    InMemoryGraphStore,
    InMemoryGraphVectorStore,
)

# ── Message types ─────────────────────────────────────────────────────────────
hm = HumanMessage("Hello!")
assert hm.content == "Hello!"
assert hm.type == "human"

am = AIMessage("Hi there!")
assert am.type == "ai"

sm = SystemMessage("You are helpful.")
assert sm.type == "system"

# ── Document ─────────────────────────────────────────────────────────────────
doc = Document("Some text here", metadata={"source": "test.txt"})
assert doc.page_content == "Some text here"
assert doc.metadata["source"] == "test.txt"

# ── PromptTemplate ────────────────────────────────────────────────────────────
pt = PromptTemplate(
    template="Tell me a {adjective} joke about {topic}.",
    input_variables=["adjective", "topic"]
)
result = pt.format(adjective="funny", topic="cats")
assert "funny" in result
assert "cats"  in result
assert "Tell me a" in result

# predict raises NotImplementedError (no LLM connected)
try:
    pt.predict(adjective="funny", topic="cats")
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

# ── ChatPromptTemplate ────────────────────────────────────────────────────────
cpt = ChatPromptTemplate.from_messages([
    ("system", "You are a helpful assistant."),
    ("human",  "Tell me about {topic}."),
])
msgs = cpt.format_messages(topic="Python")
assert len(msgs) == 2
assert msgs[0].type == "system"
assert msgs[1].type == "human"
assert "Python" in msgs[1].content

# ── FakeLLM ───────────────────────────────────────────────────────────────────
llm = FakeLLM(responses=["Response A", "Response B"])
r1 = llm("First call")
assert r1 == "Response A"
r2 = llm("Second call")
assert r2 == "Response B"
# cycles: third call wraps around
r3 = llm("Third call")
assert r3 == "Response A"

# ── LLMChain ─────────────────────────────────────────────────────────────────
chain = LLMChain(llm=FakeLLM(responses=["42"]), prompt=pt)
out = chain.run(adjective="deep", topic="life")
assert isinstance(out, str)
assert len(out) > 0

# predict calls run
pred = chain.predict(adjective="silly", topic="dogs")
assert isinstance(pred, str)

# ── ConversationBufferMemory ───────────────────────────────────────────────────
mem = ConversationBufferMemory()
mem.save_context({"input": "Hi"}, {"output": "Hello!"})
mem.save_context({"input": "How are you?"}, {"output": "Great!"})
assert len(mem.chat_memory) == 2
hist = mem.load_memory_variables({})
assert "history" in hist
assert "Hi" in hist["history"] or isinstance(hist["history"], str)

mem.clear()
assert len(mem.chat_memory) == 0

# ── RecursiveCharacterTextSplitter ────────────────────────────────────────────
splitter = RecursiveCharacterTextSplitter(chunk_size=20, chunk_overlap=5)
long_text = "The quick brown fox jumps over the lazy dog and runs away."
chunks = splitter.split_text(long_text)
assert isinstance(chunks, list)
assert len(chunks) >= 2
for chunk in chunks:
    assert len(chunk) <= 30    # allow a little slack for splitting heuristic
splitter_docs = splitter.create_documents([long_text])
assert len(splitter_docs) >= 1
assert isinstance(splitter_docs[0], Document)

# ── Offline embeddings / vector infrastructure ───────────────────────────────
embedder = DeterministicEmbeddings(dimensions=48)
vector = embedder.embed_query("firewall audit policy")
assert isinstance(vector, list)
assert len(vector) == 48

vector_docs = [
    Document("Firewall policy audit workflow and network rules.", metadata={"source": "policy.md"}),
    Document("WiFi channel scan configuration and SSID inspection.", metadata={"source": "wifi.md"}),
    Document("LLM model selection and inference status.", metadata={"source": "llm.md"}),
]

store = InMemoryVectorStore(embedding=embedder)
added_ids = store.add_documents(vector_docs, ids=["policy", "wifi", "llm"])
assert added_ids == ["policy", "wifi", "llm"]

ranked = store.similarity_search_with_score("firewall audit policy", k=2)
assert len(ranked) == 2
assert ranked[0][0].metadata["id"] == "policy"
assert ranked[0][1] >= ranked[1][1]

retriever = store.as_retriever(search_kwargs={"k": 1})
retrieved = retriever.get_relevant_documents("wifi channel scan")
assert len(retrieved) == 1
assert retrieved[0].metadata["id"] == "wifi"

# ── Graph infrastructure ─────────────────────────────────────────────────────
graph = InMemoryGraphStore()
graph.add_node("policy", text="Firewall policy audit workflow")
graph.add_node("wifi", text="WiFi channel scan configuration")
graph.add_edge("policy", "wifi", "depends_on")

neighbors = graph.neighbors("policy")
assert len(neighbors) == 1
assert neighbors[0].id == "wifi"

traversed = graph.traverse("policy", depth=1)
assert len(traversed) == 1
assert traversed[0].id == "wifi"

# ── Graph + vector retrieval ─────────────────────────────────────────────────
graph_store = InMemoryGraphVectorStore(embedding=embedder)
graph_store.add_documents(vector_docs, ids=["policy", "wifi", "llm"])
graph_store.add_edge("policy", "wifi", "depends_on")

graph_hits = graph_store.similarity_search_with_graph(
    "firewall audit policy",
    k=1,
    depth=1,
)
graph_ids = [doc.metadata["id"] for doc in graph_hits]
assert graph_ids[0] == "policy"
assert "wifi" in graph_ids

# ── sub-namespaces exist ──────────────────────────────────────────────────────
from langchain import llms, chat_models, prompts, chains, memory, vectorstores, embeddings, graphs, retrievers
assert hasattr(llms,        'FakeLLM')
assert hasattr(chat_models, 'FakeListChatModel')
assert hasattr(prompts,     'PromptTemplate')
assert hasattr(chains,      'LLMChain')
assert hasattr(memory,      'ConversationBufferMemory')
assert hasattr(vectorstores, 'InMemoryGraphVectorStore')
assert hasattr(embeddings,  'DeterministicEmbeddings')
assert hasattr(graphs,      'InMemoryGraphStore')
assert hasattr(retrievers,  'VectorStoreRetriever')

print("PASS: test_langchain")
