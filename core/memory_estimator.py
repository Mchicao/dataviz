
import math
from dataclasses import dataclass
from enum import Enum


class DataType(Enum):
    INT64 = "int64"
    STRING = "string"
    DATETIME = "dateTime"
    DOUBLE = "double"
    BOOLEAN = "boolean"
    DECIMAL = "decimal"


@dataclass
class MemoryEstimate:

    data_bytes: int
    dictionary_bytes: int
    hierarchy_bytes: int
    total_bytes: int

    @property
    def total_mb(self) -> float:
        return self.total_bytes / (1024 * 1024)


@dataclass
class ColumnMemoryEstimate:

    column_name: str
    data_type: str
    cardinality: int
    row_count: int
    estimated_mb: float
    details: MemoryEstimate


class MemoryEstimator:

    COLUMN_OVERHEAD_BYTES = 2000

    @staticmethod
    def _estimate_hash_encoding_bits(cardinality: int) -> int:
        if cardinality <= 0:
            return 0
        raw_bits = math.ceil(math.log2(cardinality + 1))

        if raw_bits <= 8:
            return 8
        if raw_bits <= 16:
            return 16
        if raw_bits <= 32:
            return 32
        return 64

    @staticmethod
    def _estimate_column_size_python(
        data_type: str, row_count: int, cardinality: int, avg_length: int = 0
    ) -> MemoryEstimate:
        dtype = MemoryEstimator._normalize_type(data_type)

        bits_per_row = MemoryEstimator._estimate_hash_encoding_bits(cardinality)
        data_bytes = math.ceil((row_count * bits_per_row) / 8)

        dict_bytes = 0

        if dtype == DataType.INT64:
            dict_bytes = cardinality * 8
        elif dtype == DataType.DOUBLE or dtype == DataType.DECIMAL:
            dict_bytes = cardinality * 8
        elif dtype == DataType.BOOLEAN:
            dict_bytes = cardinality * 1
        elif dtype == DataType.DATETIME:
            dict_bytes = cardinality * 8
        elif dtype == DataType.STRING:
            len_used = avg_length if avg_length > 0 else 20
            dict_bytes = cardinality * (8 + (len_used * 2))

        hierarchy_bytes = 0

        total = data_bytes + dict_bytes + hierarchy_bytes + MemoryEstimator.COLUMN_OVERHEAD_BYTES

        return MemoryEstimate(
            data_bytes=int(data_bytes),
            dictionary_bytes=int(dict_bytes),
            hierarchy_bytes=int(hierarchy_bytes),
            total_bytes=int(total),
        )

    @staticmethod
    def estimate_column_size(
        data_type: str, row_count: int, cardinality: int, avg_length: int = 0
    ) -> MemoryEstimate:
        from core.rust_memory_estimator import dispatch_estimate_column_size

        return dispatch_estimate_column_size(
            data_type,
            row_count,
            cardinality,
            avg_length,
            MemoryEstimator._estimate_column_size_python,
        )

    @staticmethod
    def _normalize_type(raw_type: str) -> DataType:
        t = str(raw_type).lower()
        if "int" in t or "i4" in t or "i8" in t:
            return DataType.INT64
        if "string" in t or "str" in t or "char" in t:
            return DataType.STRING
        if "date" in t or "time" in t:
            return DataType.DATETIME
        if "bool" in t:
            return DataType.BOOLEAN
        if "double" in t or "float" in t or "r8" in t or "decimal" in t or "real" in t:
            return DataType.DOUBLE
        return DataType.STRING

    @staticmethod
    def _format_bytes_python(size: float) -> str:
        power = 2**10
        n = size
        power_labels = {0: "", 1: "KB", 2: "MB", 3: "GB", 4: "TB"}
        count = 0
        while n > power and count < 4:
            n /= power
            count += 1
        return f"{n:.2f} {power_labels[count]}"

    @staticmethod
    def format_bytes(size: float) -> str:
        from core.rust_memory_estimator import dispatch_format_bytes

        return dispatch_format_bytes(size, MemoryEstimator._format_bytes_python)


@dataclass
class TableMemoryEstimate:

    table_name: str
    row_count: int
    columns: list[ColumnMemoryEstimate]
    total_mb: float


@dataclass
class ModelMemoryEstimate:

    model_name: str
    tables: list[TableMemoryEstimate]

    @property
    def total_mb(self) -> float:
        return sum(t.total_mb for t in self.tables)


def _estimate_table_memory_python(
    table_name: str, row_count: int, columns: list[dict]
) -> TableMemoryEstimate:
    col_estimates = []
    total_bytes = 0

    for col in columns:
        c_name = col.get("name", "Unknown")
        c_type = col.get("datatype", "string")
        c_card = col.get("cardinality")
        if c_card is None:
            c_card = int(min(row_count, max(100, row_count * 0.1)))

        est = MemoryEstimator._estimate_column_size_python(
            data_type=c_type, row_count=row_count, cardinality=c_card
        )

        col_est = ColumnMemoryEstimate(
            column_name=c_name,
            data_type=c_type,
            cardinality=c_card,
            row_count=row_count,
            estimated_mb=est.total_mb,
            details=est,
        )
        col_estimates.append(col_est)
        total_bytes += est.total_bytes

    return TableMemoryEstimate(
        table_name=table_name,
        row_count=row_count,
        columns=col_estimates,
        total_mb=total_bytes / (1024 * 1024),
    )


def estimate_table_memory(
    table_name: str, row_count: int, columns: list[dict]
) -> TableMemoryEstimate:
    from core.rust_memory_estimator import dispatch_estimate_table_memory

    return dispatch_estimate_table_memory(
        table_name,
        row_count,
        columns,
        _estimate_table_memory_python,
    )
