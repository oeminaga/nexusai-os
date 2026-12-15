# langchain -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: LLM interfaces, prompt templates, chains, memory, output parsers
# All network/model calls raise NotImplementedError on bare-metal.
# Useful for offline chain/prompt assembly before network ops.
# Constraints: no @property, no set(), no collections, no networking

_bstr        = str
_blist       = list
_bbytes      = bytes
_blen        = len
_bmin        = min
_brange      = range
_bdict       = dict
_bisinstance = isinstance

try:
    import _rag as _native_rag
except:
    _native_rag = None

# ─── Exceptions ──────────────────────────────────────────────────────────────

class LangChainError(Exception):        pass
class OutputParserException(Exception): pass
class LLMNetworkError(LangChainError):  pass

# ─── Schema / Messages ────────────────────────────────────────────────────────

class HumanMessage:
    def __init__(self, content, name=None, additional_kwargs=None):
        self.content            = _bstr(content)
        self.name               = name
        self.additional_kwargs  = additional_kwargs or {}
        self.type               = 'human'
    def __repr__(self): return 'HumanMessage("{}")'.format(self.content[:40])

class AIMessage:
    def __init__(self, content, name=None, additional_kwargs=None):
        self.content            = _bstr(content)
        self.name               = name
        self.additional_kwargs  = additional_kwargs or {}
        self.type               = 'ai'
    def __repr__(self): return 'AIMessage("{}")'.format(self.content[:40])

class SystemMessage:
    def __init__(self, content, name=None, additional_kwargs=None):
        self.content            = _bstr(content)
        self.name               = name
        self.additional_kwargs  = additional_kwargs or {}
        self.type               = 'system'
    def __repr__(self): return 'SystemMessage("{}")'.format(self.content[:40])

class FunctionMessage:
    def __init__(self, content, name, additional_kwargs=None):
        self.content = _bstr(content); self.name = name
        self.type    = 'function'

class ChatMessage:
    def __init__(self, content, role, additional_kwargs=None):
        self.content = _bstr(content); self.role = role
        self.type    = 'chat'


class Document:
    def __init__(self, page_content='', metadata=None):
        self.page_content = _bstr(page_content)
        self.metadata     = _bdict(metadata) if metadata else {}
    def __repr__(self):
        return 'Document(page_content="{}")'.format(self.page_content[:40])


class LLMResult:
    def __init__(self, generations=None, llm_output=None):
        self.generations = _blist(generations or [])
        self.llm_output  = _bdict(llm_output or {})


class Generation:
    def __init__(self, text='', generation_info=None):
        self.text            = _bstr(text)
        self.generation_info = generation_info or {}


# ─── Prompt Templates ─────────────────────────────────────────────────────────

class BasePromptTemplate:
    def __init__(self, template='', input_variables=None,
                 partial_variables=None, template_format='f-string'):
        self.template         = _bstr(template)
        self.input_variables  = _blist(input_variables or [])
        self.partial_variables= _bdict(partial_variables or {})
        self.template_format  = template_format

    def _render(self, kwargs):
        t = self.template
        for k, v in kwargs.items():
            t = t.replace('{' + k + '}', _bstr(v))
        return t

    def format(self, **kwargs):
        merged = _bdict(self.partial_variables)
        merged.update(kwargs)
        return self._render(merged)

    def format_messages(self, **kwargs):
        return [HumanMessage(self.format(**kwargs))]

    def partial(self, **kwargs):
        pv = _bdict(self.partial_variables)
        pv.update(kwargs)
        return PromptTemplate(
            template=self.template,
            input_variables=[v for v in self.input_variables
                              if v not in pv],
            partial_variables=pv)

    def __repr__(self):
        return 'PromptTemplate(template="{}")'.format(self.template[:40])


class PromptTemplate(BasePromptTemplate):
    @staticmethod
    def from_template(template, **kwargs):
        import_vars = []
        i = 0
        while i < _blen(template):
            if template[i] == '{':
                j = template.find('}', i)
                if j != -1:
                    var = template[i+1:j]
                    if var and var not in import_vars:
                        import_vars.append(var)
                    i = j + 1; continue
            i += 1
        return PromptTemplate(template=template,
                              input_variables=import_vars, **kwargs)

    def predict(self, **kwargs):
        raise NotImplementedError("LLM call unavailable on bare-metal NexusAI OS.")


class ChatPromptTemplate(BasePromptTemplate):
    def __init__(self, messages=None, **kwargs):
        super().__init__(**kwargs)
        self._messages = _blist(messages or [])

    @staticmethod
    def from_messages(messages):
        cpt = ChatPromptTemplate(messages=messages)
        return cpt

    def format_messages(self, **kwargs):
        out = []
        for msg in self._messages:
            if _bisinstance(msg, tuple):
                role, tmpl = msg
                text = tmpl
                for k, v in kwargs.items():
                    text = text.replace('{' + k + '}', _bstr(v))
                if role == 'system':
                    out.append(SystemMessage(text))
                elif role in ('human', 'user'):
                    out.append(HumanMessage(text))
                elif role in ('ai', 'assistant'):
                    out.append(AIMessage(text))
                else:
                    out.append(HumanMessage(text))
            elif hasattr(msg, 'format_messages'):
                out.extend(msg.format_messages(**kwargs))
            else:
                out.append(msg)
        return out


class FewShotPromptTemplate(BasePromptTemplate):
    def __init__(self, examples=None, example_prompt=None,
                 prefix='', suffix='', input_variables=None,
                 example_separator='\n\n', **kwargs):
        super().__init__(
            template=prefix,
            input_variables=_blist(input_variables or []))
        self.examples         = _blist(examples or [])
        self.example_prompt   = example_prompt
        self.suffix           = suffix
        self.example_separator= example_separator

    def format(self, **kwargs):
        parts = [self.template] if self.template else []
        for ex in self.examples:
            if self.example_prompt:
                parts.append(self.example_prompt.format(**ex))
        parts.append(self.suffix)
        joined = self.example_separator.join(p for p in parts if p)
        for k, v in kwargs.items():
            joined = joined.replace('{' + k + '}', _bstr(v))
        return joined


# ─── Output Parsers ───────────────────────────────────────────────────────────

class BaseOutputParser:
    def parse(self, text): return text
    def get_format_instructions(self): return ''
    def __call__(self, text): return self.parse(text)

class StrOutputParser(BaseOutputParser):
    def parse(self, text): return _bstr(text).strip()

class CommaSeparatedListOutputParser(BaseOutputParser):
    def parse(self, text):
        return [item.strip() for item in _bstr(text).split(',')]
    def get_format_instructions(self):
        return 'Your response should be a comma-separated list.'

class JsonOutputParser(BaseOutputParser):
    def parse(self, text):
        # Minimal JSON parser: look for {...} or [...]
        text = _bstr(text).strip()
        if text.startswith('{'):
            return _parse_json_object(text)
        if text.startswith('['):
            return _parse_json_array(text)
        raise OutputParserException('Expected JSON, got: ' + text[:40])
    def get_format_instructions(self):
        return 'Respond with valid JSON.'


def _parse_json_object(text):
    """Minimal JSON object decoder (no nested objects in values)."""
    result = {}
    text = text.strip()[1:-1]
    for pair in text.split(','):
        if ':' not in pair: continue
        k, _, v = pair.partition(':')
        k = k.strip().strip('"\'')
        v = v.strip()
        if v.startswith('"') or v.startswith("'"):
            v = v.strip('"\'')
        elif v == 'true': v = True
        elif v == 'false': v = False
        elif v == 'null': v = None
        else:
            try: v = int(v)
            except: v = v
        result[k] = v
    return result

def _parse_json_array(text):
    text = text.strip()[1:-1]
    return [v.strip().strip('"\'') for v in text.split(',') if v.strip()]


# ─── LLM Base ─────────────────────────────────────────────────────────────────

class BaseLLM:
    def __init__(self, **kwargs):
        self.model_name  = kwargs.get('model_name', 'unknown')
        self.temperature = kwargs.get('temperature', 0.7)
        self.max_tokens  = kwargs.get('max_tokens', 256)
        self._kwargs     = _bdict(kwargs)

    def predict(self, text, **kwargs):
        raise LLMNetworkError(
            "LLM inference requires network/model access unavailable on "
            "bare-metal NexusAI OS. Use the onnx module for local inference.")

    def generate(self, prompts, **kwargs):
        raise LLMNetworkError("LLM inference unavailable on bare-metal NexusAI OS")

    def __call__(self, prompt, **kwargs):
        return self.predict(prompt, **kwargs)

    def __or__(self, other):
        return _LLMChain(self, other)


class FakeLLM(BaseLLM):
    """Deterministic stub LLM for testing prompts offline."""
    def __init__(self, responses=None, **kwargs):
        super().__init__(**kwargs)
        self._responses = _blist(responses or ['<FakeLLM response>'])
        self._idx       = [0]

    def predict(self, text, **kwargs):
        r = self._responses[self._idx[0] % _blen(self._responses)]
        self._idx[0] += 1
        return r

    def generate(self, prompts, **kwargs):
        gens = [[Generation(text=self.predict(p))] for p in prompts]
        return LLMResult(generations=gens)


class OpenAI(BaseLLM):
    pass

class ChatOpenAI(BaseLLM):
    def predict_messages(self, messages, **kwargs):
        raise LLMNetworkError("Network unavailable on bare-metal NexusAI OS")

class FakeListChatModel(BaseLLM):
    """Stub chat model that cycles through a list of responses for testing."""
    def __init__(self, responses=None, **kwargs):
        super().__init__(**kwargs)
        self._responses = _blist(responses or ['<FakeListChatModel response>'])
        self._idx       = [0]

    def predict(self, text, **kwargs):
        r = self._responses[self._idx[0] % _blen(self._responses)]
        self._idx[0] += 1
        return r

    def predict_messages(self, messages, **kwargs):
        content = self.predict('')
        return AIMessage(content)


class Anthropic(BaseLLM): pass
class Cohere(BaseLLM):    pass
class HuggingFacePipeline(BaseLLM): pass


# ─── Chains ───────────────────────────────────────────────────────────────────

class _LLMChain:
    """Minimal pipe chain: prompt | llm | parser"""
    def __init__(self, *steps):
        self._steps = _blist(steps)

    def __or__(self, other):
        return _LLMChain(*self._steps, other)

    def invoke(self, inputs, **kwargs):
        val = inputs
        for step in self._steps:
            if hasattr(step, 'format') and _bisinstance(val, _bdict):
                val = step.format(**val)
            elif hasattr(step, 'format_messages') and _bisinstance(val, _bdict):
                val = step.format_messages(**val)
            elif hasattr(step, 'predict') and _bisinstance(val, _bstr):
                val = step.predict(val)
            elif hasattr(step, 'parse') and _bisinstance(val, _bstr):
                val = step.parse(val)
            elif callable(step):
                val = step(val)
        return val

    def run(self, *args, **kwargs):
        return self.invoke(kwargs or (args[0] if args else {}))

    def __call__(self, inputs, **kwargs):
        return self.invoke(inputs if _bisinstance(inputs, _bdict) else
                           {'input': inputs}, **kwargs)


class LLMChain:
    def __init__(self, llm, prompt, output_key='text', output_parser=None,
                 verbose=False, **kwargs):
        self.llm           = llm
        self.prompt        = prompt
        self.output_key    = output_key
        self.output_parser = output_parser or StrOutputParser()
        self.verbose       = verbose

    def run(self, **kwargs):
        text = self.prompt.format(**kwargs)
        return self.llm.predict(text)

    def predict(self, **kwargs):
        return self.run(**kwargs)

    def __call__(self, inputs, **kwargs):
        return {'text': self.run(**inputs)}

    def invoke(self, inputs, **kwargs):
        return self.__call__(inputs, **kwargs)


class SimpleSequentialChain:
    def __init__(self, chains, verbose=False):
        self._chains = _blist(chains)
        self.verbose = verbose

    def run(self, input_str):
        val = _bstr(input_str)
        for chain in self._chains: val = chain.run(val)
        return val


class SequentialChain:
    def __init__(self, chains, input_variables, output_variables, verbose=False):
        self._chains          = _blist(chains)
        self.input_variables  = _blist(input_variables)
        self.output_variables = _blist(output_variables)

    def __call__(self, inputs, **kwargs):
        ctx = _bdict(inputs)
        for chain in self._chains:
            result = chain(ctx)
            if _bisinstance(result, _bdict): ctx.update(result)
        return {k: ctx.get(k, '') for k in self.output_variables}


class TransformChain:
    def __init__(self, transform, input_variables, output_variables):
        self._fn             = transform
        self.input_variables = input_variables
        self.output_variables= output_variables

    def __call__(self, inputs, **kwargs): return self._fn(inputs)


# ─── Memory ───────────────────────────────────────────────────────────────────

class ConversationBufferMemory:
    def __init__(self, memory_key='history', human_prefix='Human',
                 ai_prefix='AI', return_messages=False, **kwargs):
        self.memory_key     = memory_key
        self.return_messages= return_messages
        self.chat_memory    = []

    def save_context(self, inputs, outputs):
        human = HumanMessage(inputs.get('input', ''))
        ai    = AIMessage(outputs.get(
            list(outputs.keys())[0] if outputs else 'output', ''))
        self.chat_memory.append((human, ai))

    def load_memory_variables(self, inputs):
        if self.return_messages:
            msgs = [m for pair in self.chat_memory for m in pair]
            return {self.memory_key: msgs}
        lines = []
        for pair in self.chat_memory:
            human, ai = pair
            lines.append('Human: ' + human.content)
            lines.append('AI: ' + ai.content)
        return {self.memory_key: '\n'.join(lines)}

    def clear(self): self.chat_memory = []


class ConversationSummaryMemory(ConversationBufferMemory):
    def __init__(self, llm, **kwargs):
        super().__init__(**kwargs)
        self.llm = llm


class ConversationBufferWindowMemory(ConversationBufferMemory):
    def __init__(self, k=5, **kwargs):
        super().__init__(**kwargs); self.k = k

    def load_memory_variables(self, inputs):
        recent = self._messages[-(self.k * 2):]
        if self.return_messages: return {self.memory_key: recent}
        return {self.memory_key: '\n'.join(
            ('Human: ' if _bisinstance(m, HumanMessage) else 'AI: ') + m.content
            for m in recent)}


# ─── Vectorstore / Retriever stubs ───────────────────────────────────────────

def _stable_hash(text):
    value = 2166136261
    for ch in _bstr(text):
        value ^= ord(ch)
        value = (value * 16777619) & 0xffffffff
    return value


def _tokenize_text(text):
    text = _bstr(text).lower()
    tokens = []
    current = ''
    for ch in text:
        if ('a' <= ch <= 'z') or ('0' <= ch <= '9') or ch == '_':
            current += ch
        else:
            if current:
                tokens.append(current)
                current = ''
    if current:
        tokens.append(current)
    if not tokens and text.strip():
        tokens.append(text.strip())

    bigrams = []
    i = 0
    while i + 1 < _blen(tokens):
        bigrams.append(tokens[i] + '_' + tokens[i + 1])
        i += 1
    tokens.extend(bigrams)
    return tokens


def _normalise_vector(values):
    norm_sq = 0.0
    for value in values:
        norm_sq += value * value
    if norm_sq <= 0.0:
        return values

    norm = norm_sq ** 0.5
    out = []
    for value in values:
        out.append(value / norm)
    return out


def _cosine_similarity(left, right):
    if not left or not right:
        return 0.0
    total = 0.0
    i = 0
    limit = _bmin(_blen(left), _blen(right))
    while i < limit:
        total += left[i] * right[i]
        i += 1
    return total


def _token_overlap_score(query_tokens, doc_tokens):
    if not query_tokens or not doc_tokens:
        return 0.0
    hits = 0.0
    for token in query_tokens:
        if token in doc_tokens:
            hits += 1.0
    return hits / _blen(query_tokens)


def _coerce_document(doc):
    if _bisinstance(doc, Document):
        return Document(doc.page_content, doc.metadata)
    if hasattr(doc, 'page_content'):
        return Document(doc.page_content, getattr(doc, 'metadata', {}) or {})
    return Document(doc)


def _list_contains(items, value):
    for item in items:
        if item == value:
            return True
    return False


def _text_to_bytes(text):
    if _bisinstance(text, _bbytes):
        return text
    return _bstr(text).encode('utf-8')


def _native_text_to_str(value):
    if _bisinstance(value, _bbytes):
        try:
            return value.decode('utf-8')
        except:
            return value.decode('latin-1')
    return _bstr(value)


def _document_identity(doc):
    metadata = getattr(doc, 'metadata', {}) or {}
    doc_id = metadata.get('_graph_node_id',
                          metadata.get('_vector_id',
                                       metadata.get('id', '')))
    return _bstr(doc_id) + '|' + _bstr(getattr(doc, 'page_content', ''))


def _has_native_rag():
    return (_native_rag is not None and
            hasattr(_native_rag, 'index_text') and
            hasattr(_native_rag, 'query') and
            hasattr(_native_rag, 'query_graph'))


class VectorStoreRetriever:
    def __init__(self, vectorstore, search_kwargs=None):
        self.vectorstore = vectorstore
        self.search_kwargs = _bdict(search_kwargs or {})

    def get_relevant_documents(self, query):
        return self.vectorstore.similarity_search(query, **self.search_kwargs)

    def invoke(self, input, **kwargs):
        if _bisinstance(input, _bdict):
            query = input.get('query', input.get('input', ''))
        else:
            query = input
        merged = _bdict(self.search_kwargs)
        merged.update(kwargs)
        return self.vectorstore.similarity_search(query, **merged)

    def __call__(self, input, **kwargs):
        return self.invoke(input, **kwargs)

class VectorStore:
    def similarity_search(self, query, k=4, **kwargs):
        raise NotImplementedError(
            "Vectorstore search is unavailable without a concrete store")
    def similarity_search_with_score(self, query, k=4, **kwargs):
        raise NotImplementedError("Unavailable on bare-metal NexusAI OS")
    def add_documents(self, docs, **kwargs):
        raise NotImplementedError("Unavailable on bare-metal NexusAI OS")
    def as_retriever(self, **kwargs):
        search_kwargs = _bdict(kwargs.get('search_kwargs') or {})
        if 'k' in kwargs and 'k' not in search_kwargs:
            search_kwargs['k'] = kwargs['k']
        return VectorStoreRetriever(self, search_kwargs=search_kwargs)


class InMemoryVectorStore(VectorStore):
    def __init__(self, embedding=None):
        self._docs   = []
        self._vectors = []
        self._tokens = []
        self.embedding = embedding
        self._native_rag = _native_rag if _has_native_rag() else None
        self._native_docs = {}

    def _native_enabled(self):
        return self._native_rag is not None

    def _native_query_documents(self, query, k=4, graph=False):
        if not self._native_enabled():
            return []

        fetch_k = int(k) if k else 0
        if fetch_k <= 0:
            return []
        if fetch_k < 4:
            fetch_k = 4
        if fetch_k > 6:
            fetch_k = 6
        max_docs = fetch_k if graph else k

        rows = (self._native_rag.query_graph(query, fetch_k)
                if graph else self._native_rag.query(query, fetch_k))
        out = []
        seen = []
        for row in _blist(rows):
            if not (_bisinstance(row, tuple) or _bisinstance(row, list)):
                continue
            if _blen(row) < 2:
                continue

            doc_id = _bstr(row[0])
            chunk_text = _native_text_to_str(row[1])
            identity = doc_id + '|' + chunk_text
            if _list_contains(seen, identity):
                continue
            seen.append(identity)

            cached = self._native_docs.get(doc_id)
            if cached is not None:
                metadata = _bdict(cached.metadata)
            else:
                metadata = {}
            metadata['id'] = doc_id
            metadata['_vector_id'] = doc_id
            if '_graph_node_id' not in metadata:
                metadata['_graph_node_id'] = doc_id
            out.append(Document(chunk_text, metadata))
            if _blen(out) >= max_docs:
                break
        return out

    @classmethod
    def from_documents(cls, docs, embedding=None, **kwargs):
        store = cls(embedding=embedding)
        store.add_documents(docs, **kwargs)
        return store

    @classmethod
    def from_texts(cls, texts, embedding=None, metadatas=None, **kwargs):
        docs = []
        metas = _blist(metadatas or [])
        for i, text in enumerate(_blist(texts)):
            meta = metas[i] if i < _blen(metas) else {}
            docs.append(Document(text, meta))
        return cls.from_documents(docs, embedding=embedding, **kwargs)

    def add_texts(self, texts, metadatas=None, **kwargs):
        docs = []
        metas = _blist(metadatas or [])
        for i, text in enumerate(_blist(texts)):
            meta = metas[i] if i < _blen(metas) else {}
            docs.append(Document(text, meta))
        return self.add_documents(docs, **kwargs)

    def add_documents(self, docs, **kwargs):
        ids = _blist(kwargs.get('ids') or [])
        out_ids = []
        active_embedding = self.embedding or DeterministicEmbeddings()
        for i, raw_doc in enumerate(_blist(docs)):
            doc = _coerce_document(raw_doc)
            metadata = _bdict(doc.metadata)
            if i < _blen(ids):
                doc_id = _bstr(ids[i])
            else:
                doc_id = _bstr(metadata.get('id') or metadata.get('_vector_id')
                               or ('doc-' + _bstr(_blen(self._docs) + _blen(out_ids))))
            metadata['id'] = doc_id
            metadata['_vector_id'] = doc_id
            stored = Document(doc.page_content, metadata)
            self._docs.append(stored)
            self._native_docs[doc_id] = stored
            if self._native_enabled():
                self._native_rag.index_text(doc_id, _text_to_bytes(stored.page_content))
            else:
                self._tokens.append(_tokenize_text(stored.page_content))
                self._vectors.append(active_embedding.embed_query(stored.page_content))
            out_ids.append(doc_id)

        self.embedding = active_embedding
        return out_ids

    def similarity_search_with_score(self, query, k=4, **kwargs):
        if self._native_enabled():
            docs = self._native_query_documents(query, k=k, graph=False)
            ranked = []
            score = _blen(docs)
            for doc in docs:
                ranked.append((doc, float(score)))
                score -= 1
            return ranked

        query_tokens = _tokenize_text(query)
        query_vector = []
        if self.embedding is not None:
            query_vector = self.embedding.embed_query(query)

        ranked = []
        for idx, doc in enumerate(self._docs):
            vector_score = _cosine_similarity(query_vector, self._vectors[idx])
            token_score = _token_overlap_score(query_tokens, self._tokens[idx])
            score = (0.85 * vector_score) + (0.15 * token_score)
            ranked.append((doc, score))

        ranked.sort(key=lambda item: -item[1])
        return ranked[:k]

    def similarity_search(self, query, k=4, **kwargs):
        return [doc for doc, _score in self.similarity_search_with_score(query, k=k, **kwargs)]


class GraphNode:
    def __init__(self, node_id, text='', metadata=None, document=None):
        self.id = _bstr(node_id)
        self.text = _bstr(text)
        self.metadata = _bdict(metadata or {})
        self.document = document

    def __repr__(self):
        return 'GraphNode(id="{}")'.format(self.id)


class GraphEdge:
    def __init__(self, source, target, relation='related_to', metadata=None):
        self.source = _bstr(source)
        self.target = _bstr(target)
        self.relation = _bstr(relation)
        self.metadata = _bdict(metadata or {})

    def __repr__(self):
        return 'GraphEdge({}->{}, relation="{}")'.format(
            self.source, self.target, self.relation)


class GraphStore:
    def add_node(self, node_id, text='', metadata=None, document=None):
        raise NotImplementedError('Unavailable on bare-metal NexusAI OS')

    def add_edge(self, source, target, relation='related_to', metadata=None):
        raise NotImplementedError('Unavailable on bare-metal NexusAI OS')

    def neighbors(self, node_id, relation=None, direction='both'):
        raise NotImplementedError('Unavailable on bare-metal NexusAI OS')


class InMemoryGraphStore(GraphStore):
    def __init__(self):
        self._nodes = []
        self._edges = []

    def _find_node(self, node_id):
        node_id = _bstr(node_id)
        for node in self._nodes:
            if node.id == node_id:
                return node
        return None

    def add_node(self, node_id, text='', metadata=None, document=None):
        node = self._find_node(node_id)
        if node is None:
            node = GraphNode(node_id, text=text, metadata=metadata, document=document)
            self._nodes.append(node)
            return node

        if text:
            node.text = _bstr(text)
        if metadata:
            merged = _bdict(node.metadata)
            merged.update(metadata)
            node.metadata = merged
        if document is not None:
            node.document = document
        return node

    def add_document(self, doc, node_id=None):
        doc = _coerce_document(doc)
        node_id = node_id or doc.metadata.get('id') or doc.metadata.get('_vector_id')
        if not node_id:
            node_id = 'node-' + _bstr(_blen(self._nodes))
        metadata = _bdict(doc.metadata)
        metadata['_graph_node_id'] = _bstr(node_id)
        stored = Document(doc.page_content, metadata)
        return self.add_node(node_id, text=stored.page_content,
                             metadata=stored.metadata, document=stored)

    def add_edge(self, source, target, relation='related_to', metadata=None):
        source = _bstr(source)
        target = _bstr(target)
        relation = _bstr(relation)
        if self._find_node(source) is None:
            self.add_node(source)
        if self._find_node(target) is None:
            self.add_node(target)

        for edge in self._edges:
            if edge.source == source and edge.target == target and edge.relation == relation:
                if metadata:
                    merged = _bdict(edge.metadata)
                    merged.update(metadata)
                    edge.metadata = merged
                return edge

        edge = GraphEdge(source, target, relation=relation, metadata=metadata)
        self._edges.append(edge)
        return edge

    def get_node(self, node_id):
        return self._find_node(node_id)

    def neighbors(self, node_id, relation=None, direction='both'):
        node_id = _bstr(node_id)
        if relation is not None:
            relation = _bstr(relation)

        out = []
        for edge in self._edges:
            other_id = None
            if direction in ('out', 'both') and edge.source == node_id:
                if relation is None or edge.relation == relation:
                    other_id = edge.target
            elif direction in ('in', 'both') and edge.target == node_id:
                if relation is None or edge.relation == relation:
                    other_id = edge.source

            if other_id is None:
                continue

            node = self._find_node(other_id)
            if node is not None and not _list_contains([item.id for item in out], node.id):
                out.append(node)
        return out

    def traverse(self, node_id, depth=1, relation=None):
        frontier = [_bstr(node_id)]
        seen = [_bstr(node_id)]
        out = []
        level = 0
        while level < depth:
            next_frontier = []
            for current in frontier:
                for node in self.neighbors(current, relation=relation, direction='both'):
                    if _list_contains(seen, node.id):
                        continue
                    seen.append(node.id)
                    next_frontier.append(node.id)
                    out.append(node)
            frontier = next_frontier
            level += 1
        return out

    def documents_for_nodes(self, node_ids):
        docs = []
        for node_id in _blist(node_ids):
            node = self._find_node(node_id)
            if node is None:
                continue
            if node.document is not None:
                docs.append(node.document)
            else:
                docs.append(Document(node.text, node.metadata))
        return docs


class InMemoryGraphVectorStore(InMemoryVectorStore):
    def __init__(self, embedding=None):
        super().__init__(embedding=embedding)
        self.graph = InMemoryGraphStore()

    def add_documents(self, docs, **kwargs):
        doc_ids = InMemoryVectorStore.add_documents(self, docs, **kwargs)
        start = _blen(self._docs) - _blen(doc_ids)
        i = 0
        while i < _blen(doc_ids):
            doc = self._docs[start + i]
            node_id = doc_ids[i]
            doc.metadata['_graph_node_id'] = node_id
            self.graph.add_document(doc, node_id=node_id)
            i += 1

        for link in _blist(kwargs.get('links') or []):
            if _bisinstance(link, GraphEdge):
                self.graph.add_edge(link.source, link.target, link.relation, link.metadata)
            elif _bisinstance(link, tuple) or _bisinstance(link, list):
                if _blen(link) >= 2:
                    relation = link[2] if _blen(link) > 2 else 'related_to'
                    metadata = link[3] if _blen(link) > 3 else None
                    self.graph.add_edge(link[0], link[1], relation, metadata)
        return doc_ids

    def add_edge(self, source, target, relation='related_to', metadata=None):
        return self.graph.add_edge(source, target, relation=relation, metadata=metadata)

    def similarity_search_with_graph(self, query, k=4, depth=1, relation=None, **kwargs):
        if self._native_enabled():
            root_docs = self._native_query_documents(query, k=k, graph=True)
        else:
            root_docs = self.similarity_search(query, k=k, **kwargs)
        if depth <= 0:
            return root_docs

        out = []
        seen_ids = []

        def _append_doc(doc):
            doc_id = _document_identity(doc)
            if _list_contains(seen_ids, doc_id):
                return
            seen_ids.append(doc_id)
            out.append(doc)

        for doc in root_docs:
            _append_doc(doc)
            node_id = doc.metadata.get('_graph_node_id') or doc.metadata.get('_vector_id')
            if not node_id:
                continue
            for node in self.graph.traverse(node_id, depth=depth, relation=relation):
                linked_doc = node.document or Document(node.text, node.metadata)
                _append_doc(linked_doc)
        return out


class FAISS(InMemoryVectorStore): pass
class Chroma(InMemoryVectorStore): pass


# ─── Text splitters ───────────────────────────────────────────────────────────

class RecursiveCharacterTextSplitter:
    def __init__(self, chunk_size=1000, chunk_overlap=200,
                 separators=None, **kwargs):
        self.chunk_size    = chunk_size
        self.chunk_overlap = chunk_overlap
        self.separators    = _blist(separators or ['\n\n', '\n', ' ', ''])

    def split_text(self, text):
        chunks = []
        start  = 0
        n      = _blen(text)
        while start < n:
            end = _bmin(start + self.chunk_size, n)
            chunks.append(text[start:end])
            start += self.chunk_size - self.chunk_overlap
        return chunks

    def create_documents(self, texts, metadatas=None):
        docs = []
        for i, text in enumerate(_blist(texts)):
            meta = _blist(metadatas)[i] if metadatas else {}
            for chunk in self.split_text(text):
                docs.append(Document(page_content=chunk, metadata=meta))
        return docs

    def split_documents(self, docs):
        out = []
        for doc in docs:
            for chunk in self.split_text(doc.page_content):
                out.append(Document(page_content=chunk,
                                    metadata=_bdict(doc.metadata)))
        return out


class CharacterTextSplitter(RecursiveCharacterTextSplitter):
    pass


# ─── Embeddings ───────────────────────────────────────────────────────────────

class Embeddings:
    def embed_documents(self, texts):
        return [self.embed_query(text) for text in _blist(texts)]
    def embed_query(self, text):
        raise NotImplementedError("Embeddings require network on bare-metal NexusAI OS")

class DeterministicEmbeddings(Embeddings):
    def __init__(self, dimensions=64, char_ngram_size=3, **kwargs):
        dimensions = int(dimensions) if dimensions else 64
        if dimensions < 8:
            dimensions = 8
        self.dimensions = dimensions
        self.char_ngram_size = int(char_ngram_size) if char_ngram_size else 3

    def _apply_feature(self, vector, feature, weight):
        slot_hash = _stable_hash(feature)
        slot = slot_hash % self.dimensions
        sign = -1.0 if (slot_hash & 1) else 1.0
        vector[slot] += sign * weight

    def embed_query(self, text):
        tokens = _tokenize_text(text)
        vector = [0.0] * self.dimensions
        for token in tokens:
            self._apply_feature(vector, token, 1.0)
            if self.char_ngram_size > 0 and _blen(token) >= self.char_ngram_size:
                limit = _blen(token) - self.char_ngram_size + 1
                i = 0
                while i < limit:
                    self._apply_feature(vector, token[i:i + self.char_ngram_size], 0.5)
                    i += 1
        return _normalise_vector(vector)


class LocalEmbeddings(DeterministicEmbeddings):
    pass


class OpenAIEmbeddings(DeterministicEmbeddings):
    def __init__(self, model='text-embedding-3-small', **kwargs):
        super().__init__(**kwargs)
        self.model = model
        self.offline = True


class HuggingFaceEmbeddings(DeterministicEmbeddings):
    def __init__(self, model_name='sentence-transformers/offline-hash', **kwargs):
        super().__init__(**kwargs)
        self.model_name = model_name
        self.offline = True


# ─── Tools ────────────────────────────────────────────────────────────────────

class BaseTool:
    name        = 'tool'
    description = ''

    def run(self, input, **kwargs):
        raise NotImplementedError("Tool '{}' not implemented".format(self.name))

    def __call__(self, input, **kwargs):
        return self.run(input, **kwargs)

    def arun(self, input, **kwargs):
        raise NotImplementedError("Async unavailable on bare-metal NexusAI OS")


def tool(func=None, name=None, description=None, return_direct=False):
    """Decorator to turn a function into a LangChain Tool."""
    def _wrap(f):
        class _FuncTool(BaseTool):
            pass
        t = _FuncTool()
        t.name        = name or f.__name__
        t.description = description or (f.__doc__ or '')
        t.run         = f
        return t
    if func is not None:
        return _wrap(func)
    return _wrap


# ─── Agents ───────────────────────────────────────────────────────────────────

class AgentExecutor:
    def __init__(self, agent, tools, verbose=False, max_iterations=15,
                 handle_parsing_errors=False, **kwargs):
        self.agent         = agent
        self.tools         = _blist(tools)
        self.verbose       = verbose
        self.max_iterations= max_iterations

    def run(self, input, **kwargs):
        raise LLMNetworkError(
            "Agent execution requires LLM (unavailable on bare-metal NexusAI OS)")

    def invoke(self, inputs, **kwargs):
        return self.run(inputs.get('input', ''))

    def __call__(self, inputs, **kwargs):
        return self.invoke(inputs, **kwargs)


# ─── Runnable interface (LCEL) ────────────────────────────────────────────────

class Runnable:
    def invoke(self, input, config=None, **kwargs): return input
    def batch(self, inputs, config=None, **kwargs):
        return [self.invoke(i, config, **kwargs) for i in inputs]
    def __or__(self, other):
        return _LLMChain(self, other)

class RunnablePassthrough(Runnable):
    def __init__(self, assign=None):
        self._assign = assign or {}
    def invoke(self, input, config=None, **kwargs):
        if _bisinstance(input, _bdict):
            out = _bdict(input)
            out.update(self._assign)
            return out
        return input

class RunnableLambda(Runnable):
    def __init__(self, func):
        self._func = func
    def invoke(self, input, config=None, **kwargs): return self._func(input)

class RunnableMap(Runnable):
    def __init__(self, steps):
        self._steps = _bdict(steps)
    def invoke(self, input, config=None, **kwargs):
        return {k: v.invoke(input) for k, v in self._steps.items()}

# ─── llms / chat_models sub-namespace ────────────────────────────────────────

class llms:
    OpenAI             = OpenAI
    FakeLLM            = FakeLLM
    HuggingFacePipeline= HuggingFacePipeline

class chat_models:
    ChatOpenAI         = ChatOpenAI
    FakeListChatModel  = FakeListChatModel

class schema:
    HumanMessage = HumanMessage
    AIMessage    = AIMessage
    SystemMessage= SystemMessage
    Document     = Document

class prompts:
    PromptTemplate         = PromptTemplate
    ChatPromptTemplate     = ChatPromptTemplate
    FewShotPromptTemplate  = FewShotPromptTemplate

class chains:
    LLMChain               = LLMChain
    SimpleSequentialChain  = SimpleSequentialChain
    SequentialChain        = SequentialChain
    TransformChain         = TransformChain

class memory:
    ConversationBufferMemory       = ConversationBufferMemory
    ConversationSummaryMemory      = ConversationSummaryMemory
    ConversationBufferWindowMemory = ConversationBufferWindowMemory

class output_parsers:
    StrOutputParser                  = StrOutputParser
    CommaSeparatedListOutputParser   = CommaSeparatedListOutputParser
    JsonOutputParser                 = JsonOutputParser

class text_splitter:
    RecursiveCharacterTextSplitter = RecursiveCharacterTextSplitter
    CharacterTextSplitter          = CharacterTextSplitter

class vectorstores:
    FAISS          = FAISS
    Chroma         = Chroma
    InMemoryVectorStore = InMemoryVectorStore
    InMemoryGraphVectorStore = InMemoryGraphVectorStore

class embeddings:
    DeterministicEmbeddings = DeterministicEmbeddings
    LocalEmbeddings         = LocalEmbeddings
    OpenAIEmbeddings     = OpenAIEmbeddings
    HuggingFaceEmbeddings= HuggingFaceEmbeddings

class retrievers:
    VectorStoreRetriever = VectorStoreRetriever

class graphs:
    GraphNode                = GraphNode
    GraphEdge                = GraphEdge
    InMemoryGraphStore       = InMemoryGraphStore
    InMemoryGraphVectorStore = InMemoryGraphVectorStore

class agents:
    AgentExecutor = AgentExecutor

class tools:
    BaseTool = BaseTool

class runnables:
    Runnable            = Runnable
    RunnablePassthrough = RunnablePassthrough
    RunnableLambda      = RunnableLambda
    RunnableMap         = RunnableMap
