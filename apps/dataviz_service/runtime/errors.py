
from __future__ import annotations


class DataVizRuntimeError(Exception):
    pass


class UnknownFieldError(DataVizRuntimeError):
    pass


class UnsupportedVisualError(DataVizRuntimeError):
    pass


class InvalidVisualSpecError(DataVizRuntimeError):
    pass


class MissingDatasourceError(DataVizRuntimeError):
    pass


class QueryInputTooLargeError(DataVizRuntimeError):
    pass


class RuntimeMaterializationError(DataVizRuntimeError):
    pass


class OpaqueDAXExecutionUnavailableError(RuntimeMaterializationError):
    pass


class SemanticRLSUnavailableError(DataVizRuntimeError):
    pass
