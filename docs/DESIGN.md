# Typhoon 语言设计（v0 草案，2026-09-09）

> 状态：v0 草案，对应项目重启后的第一版设计。
> 除第 9 节「开放问题」外，本文所有条目均已定稿，实现时以本文为准；要改需要先改本文。
> 约定：散文用中文，标识符、关键字、代码、错误信息一律用英文。

---

## 1. 定位与目标

### 1.1 一句话定位

> **大括号块 + Python 式易写表达式，Go/Nim 的静态语义，Rust 写的工具链，输出单二进制。**

### 1.2 我们要做的事

- **Python 式易写语法 + 统一 `{}` 大括号块**：全语言统一使用 `{ ... }` 划分块结构（无显著缩进、无块头 `:`），语句以 `;` 结束、块尾表达式作为块的值（RFC-0015），同时保留无括号控制流头、`for x in ...`、推导式、f-string、局部类型推断等 Python 式可读性。
- **静态强类型**：所有类型在编译期确定。函数签名必须显式标注，函数体内的局部变量由编译器推断。没有 `Any`，没有由运行时类型驱动的动态分发。
- **AOT 编译为原生单二进制**：`typhoon build main.ty` 产出原生可执行文件：runtime、GC 以及程序通过 `@link` 链接的 C 代码一律静态链接进产物，二进制唯一的动态依赖是 runtime 本身已链接的系统库，驱动在每次原生构建结束时校验动态依赖白名单（RFC-0007 §4.5）。部署时不需要解释器、不需要虚拟机、不需要 `site-packages`。
- **性能对标 Go**：单线程基准与 Go 打平，详见第 2 节。

### 1.3 路线选择：Python 式易写，而不是 Python 兼容

这是整个项目最重要的决定，它决定了后面所有取舍。业界让 Python「变快」的项目大致分两类：一类保 Python 兼容性，一类只保易写体验。

| 项目 | 路线 | 代价 |
|---|---|---|
| mypyc | 编译 Python 子集，保留 CPython 对象模型 | 受制于 `PyObject`、引用计数与 GIL，加速有天花板 |
| Codon | 重新实现 Python 语义的静态编译器，追求源码基本兼容 | 兼容性长尾无穷无尽，语义偏差长期咬人 |
| Mojo | Python 超集 + 系统级新语法 | 同时背负 CPython 互操作与一整套新语义两份复杂度 |
| Nim | Python 风味缩进语法 + 完全自有的静态语义 | 与 Python 生态不互通，生态要自己长 |
| **typhoon** | **统一 `{}` 大括号块 + `;` 结束的语句与块值 + Python 式表达式 + 自有静态语义** | **不兼容 Python 生态，但语法与语义从第一天起就为性能、可读性与静态检查设计** |

typhoon 走自有静态语言路线：**借鉴 Python 的表达式易写性，统一大括号块，不借动态语义，也不借生态。**

好处是编译器永远不必为 `__getattr__`、`eval`、猴子补丁、元类这类动态特性留后门，对象布局、方法分发、内存表示可以完全按性能来设计；坏处是没有 pip 生态可用，标准库必须自己长出来。这个交换是有意识做出的，不再讨论。

### 1.4 非目标（Non-goals）

明确写下来，以后有人提议时直接引用本节：

- **不追求 CPython 兼容**：typhoon 不承诺任何 `.py` 文件可以原样编译通过。
- **不支持 `eval` / `exec` / 运行时代码生成。**
- **不支持猴子补丁**：struct、方法、函数在编译期定型，运行时不可替换。
- **不支持元类（metaclass）与 `__getattr__` / `__setattr__` 拦截。**
- **不支持运行时给对象增删属性**：对象布局编译期固定，字段访问编译为常量偏移。
- **不做运行时反射**：不提供 Go `reflect` 式的运行时类型描述符与动态字段访问（这需要类似 `Any` 的装箱，违背 1.2 节的静态分发承诺，也增加单二进制体积）。编译期反射（在编译期遍历 struct 字段、union 变体与 enum 成员、经单态化展开）见 RFC-0016 与 RFC-0018。
- **不做 CPython C 扩展（CPython ABI）互操作**：numpy / pandas 不能直接用。普通 C FFI 是另一回事，见 [RFC-0007](rfcs/0007-c-ffi.md)（仅原生后端支持，wasm 与 playground 在编译期拒绝调用 C 的程序）。
- **`int` 不是大整数**：`int` 就是 64 位有符号整数，溢出回绕。需要任意精度时用库类型（未来）。

---

## 2. 性能目标：单线程对标 Go

目标不是「比 Python 快」——那是必然的、没有信息量的目标——而是**在单线程基准上与 Go 打平**。Go 是一个诚实的参照物：同样是 GC 语言、同样 AOT、同样不做全程序特化，且它的编译产物是业界公认「够快」的基线。凡是 typhoon 明显慢于 Go 的地方，都说明我们的实现有真问题，而不是语言设计的必然代价。

「里程碑」一列表示该目标从哪个里程碑开始成为**退出标准**（exit criterion），在此之前只观测、不阻塞。

| 基准 | 类型 | 目标（相对 Go 耗时） | 里程碑 |
|---|---|---|---|
| fib(35)、循环求和 | 纯 CPU、递归 | ≤ 1.0x | M1 |
| nbody、mandelbrot、spectral-norm | 浮点数值 | ≤ 1.0x | M1 |
| fannkuch-redux | 整数数组 | ≤ 1.0x | M2 |
| binary-trees | 分配密集 | ≤ 2.0x（Boehm 阶段）→ ≤ 1.0x（逃逸分析 + 新 GC 后） | M2 → M5 |
| 字符串拼接/fasta | 字符串 | ≤ 1.5x → ≤ 1.0x | M2 → M4 |
| k-nucleotide | dict 密集 | ≤ 1.5x → ≤ 1.0x | M3 → M4 |
| 并发基准 | goroutine 风格 | 未定义，见开放问题 | M6+ |

### 2.1 为什么纯 CPU 基准打平是合理预期

在 CPU 密集、几乎不分配的代码上，**LLVM `-O2` 通常优于 Go 的 gc 编译器**：

- **自动向量化**：LLVM 有成熟的 loop vectorizer / SLP vectorizer，gc 编译器基本没有。
- **激进内联与过程间优化**：LLVM 的内联启发式、常量传播、循环不变量外提都比 gc 更进一步；gc 出于编译速度考虑刻意保守。
- **泛型实现方式**：typhoon 做**单态化**（每个类型实参生成一份特化代码），Go 的泛型用 GC shape stenciling + dictionary，指针类型共享同一份代码并带字典间接层，数值代码上会吃亏。
- **语义上的让路**：`int` 固定为 i64 且溢出回绕（无溢出检查分支）；`range` 循环编译为计数循环、循环体内不做边界检查（索引由编译器证明在界内）。这两条使内层循环能干净地降低为 LLVM 的规范循环形式。

因此从 M1 起，fib、nbody、mandelbrot、spectral-norm 这类基准打平 Go 是**预期结果**而不是挑战目标；做不到说明是我们的 lowering 有问题（例如没有把局部变量放进寄存器、每次运算都走 runtime 调用）。

### 2.2 Go 难打平的地方：分配密集型代码

真正难的是分配密集的场景（binary-trees 是典型）。Go 在这里有三件我们 MVP 阶段没有的武器：

| 能力 | Go | typhoon MVP |
|---|---|---|
| 逃逸分析 | 有，非逃逸对象直接栈分配 | 无，全部堆分配 |
| 分配路径 | 每 P 私有的 mcache，指针碰撞式快速路径，无锁 | Boehm 的通用分配器 |
| GC | 精确、并发标记、写屏障，STW 只有亚毫秒 | Boehm 保守式、stop-the-world 标记清扫 |

要在这类基准上追平 Go，需要按顺序做三件事：

1. **在 IR 上做逃逸分析**，把不逃逸的对象改为栈分配（M5）。这是收益最大的一步——binary-trees 里绝大多数节点其实是短命的。
2. **替换 Boehm**：评估 RC + move 语义（Nim ORC 模型，编译期插入引用计数、循环用 cycle collector 兜底）或精确分代 GC。Boehm 的保守扫描既拖慢标记，也会造成不确定的内存滞留。
3. **调优 runtime 数据结构**：dict 采用插入有序的紧凑哈希表（含单槽最近探测缓存）与切片键无分配探测路径；`str` 保持不可变原子分配的 `{byte_len, char_len, bytes}` 头部布局，并将 I/O、有损解码、拼接与 `join` 收口到单趟校验、单次分配直写的统一构造入口，避免中间缓冲与多余分配。

字符串与 dict 基准的目标之所以分两阶段（M2/M3 先 ≤1.5x，M4 再 ≤1.0x），正是因为第 3 步排在 M4。

### 2.3 并发

并发是独立子系统，模型尚未选定（见第 9 节），**M6 之前不在范围内**，也不设性能目标。需要注意的是：并发模型的选择会反向约束 GC 与栈的设计（例如 goroutine 风格的可增长栈与保守 GC 基本冲突），所以在 M5 决定 GC 方案时必须把这一点一并考虑。

### 2.4 测量方法

任何性能声明都必须来自 `bench/run.sh` 的实测（见第 7 节）：同一台机器、同一次运行、各跑 N 次取中位数、报告相对 Go 的比值。禁止凭「LLVM 应该更快」下结论。基准对照的 Go 版本固定在 `bench/GO_VERSION`，升级时同步更新。

---

## 3. 语法

以下每个特性给一个最小示例。完整可运行示例见 `examples/` 目录。

### 3.1 词法与块结构

- 全语言统一使用 `{ ... }` 划分块结构（`fn`、`if` / `else if` / `else`、`while`、`for`、`match`、`struct`、`union`、`enum`、`impl`、`trait`），开花括号 `{` 须与块头的最后一个 token 位于同一行；不支持独立块语句 `{ ... }`。空块直接写作 `{}`（不再有 `pass` 关键字），多条语句与多个声明都可以写在同一行（如 `if x < 0 { return 0; }`、`let a = 1; let b = 2;`）。
- 缩进无语法语义，空格与水平制表符 `\t` 均作为普通空白处理（风格约定为 4 空格）。
- 注释用 `#`，到行尾结束。没有块注释。
- 语句（`let`、赋值、复合赋值、表达式语句、`return`、`break`、`continue`）与无体声明（`import`、`const`、必需的 trait 方法签名、`extern` 函数签名）以 `;` 结束（RFC-0015 §4.3）；`if` / `while` / `for` / `match` 语句与带体的声明（`fn`、`struct`、`union`、`enum`、`impl`、`trait`、`extern`）不需要 `;`，块语句后可以多写一个 `;`，其他位置多余的 `;` 报 ``unnecessary `;` ``。冒号 `:` 仅保留在类型标注、泛型约束、字典字面量/推导式、字符串切片与 f-string 格式说明符中。
- **块值与尾表达式**（RFC-0015 §4.5、§4.8）：块内最后一个不带 `;` 的表达式称为该块的**尾表达式（tail）**，它产出块的值——函数体、`if` / `else` 分支与 `match` 分支均可通过尾表达式产出值（见 3.2、3.5、3.10）；块末尾不带 `;` 的 `if` / `match` 同样可作为开放块的尾表达式。没有尾表达式的块**没有值**，不会隐式变成 `None`（即使期望类型为 `T | None`）；在期望 `T | None` 的位置，除字面量 `None` 外的其他 `None` 类型尾表达式（例如返回 unit 的调用 `log()`）同样报错（RFC-0015 §4.5 #4–#5）。不支持裸块表达式 `{ ... }`：表达式位置的 `{` 始终是 `dict` / `set` 字面量或推导式，`{}` 是空 `dict`。
- 换行是空白（RFC-0015 §4.4）：任意 token 之间都可以换行，行首的二元运算符与 `.` 方法链继续上一行的表达式（如 `s\n    .strip()`），`}` 与 `else` 可以分行。换行只在以下七条规则中有意义：(1) 缺 `;` 且下一个 token 位于行首时，在上一行行尾报 ``expected `;` after ...``，并把下一行当作下一条语句；(2) `return` 的值须从 `return` 所在行开始；(3) `struct` 字段与 `union` 变体 / `enum` 成员以 `,` 或换行分隔，`match` 分支以换行分隔；(4) 块的 `{` 须与块头同行；(5) 后缀 `?`、调用的 `(` 与下标的 `[` 须与其操作数同行（行首的 `(` / `[` 开启新的操作数，泛型调用 `a<b>(c)` 的 `(` 也须与 `>` 同行）；(6) `@derive(...)` 与 `@link(...)` 独占一行；(7) 不带括号的元组在行尾的 `,` 处结束，多行元组须加括号。
- **丢弃值的表达式语句必须为调用表达式**（或其后跟 `?` 的调用，如 `validate(x)?;`，RFC-0004），其他带 `;` 的裸表达式语句在编译期报 `value is not used`，help 说明哪些表达式可以单独成句，以及如何保留它（`let _ = ...;`，或对含 `?` 的 `None` 类型表达式显式检查）或删掉它（RFC-0015 §4.9 #1）。块的尾表达式不走 `value is not used`，而是按所在块的求值上下文检查（RFC-0015 §4.5 #3、§4.9 #2）：在丢弃上下文（返回 unit 的函数体、循环体、语句位 `if` / `match` 分支）里产出非 `None` 值会报错（`Result` 报 ``unused `Result` value``，其余类型提示补 `;` 或删去）。
- **`Result` 不能被静默丢弃**（RFC-0004、RFC-0015 §4.9 #3）：顶层类型为 `Result<T, E>` 的表达式语句或丢弃上下文尾表达式报 ``unused `Result` value``，要么用 `?` 传播、用 `if r is Err { ... }` 或 `match` 处理、用 `.expect("...")` 断言，要么写 `let _ = f();` 显式丢弃（`_` 是普通名字）。只看顶层类型：`Result<T, E> | None` 与含 `Result` 的 tuple 不算。表达式语句在泛型条目中按代入前的类型判断，类型参数永远不触发：检查型泛型在定义处判断一次，模板泛型由一遍只保留该诊断的定义处检查判断，实例只重判那一遍定不了类型的语句；丢弃上下文的尾表达式则按代入后的具体类型检查，因此模板泛型实例化出 `Result` 尾表达式时同样报 ``unused `Result` value``。

```typhoon
# this is a comment
fn main() {
    let mut total = 0;
    for i in range(10) {
        total = total + i;
    }
    print(total);
}
```

### 3.2 函数

关键字是 `fn` 而不是 `def`。选 `fn` 的理由：`def` 在读者心里绑定了「运行时定义一个可被替换的对象」，而 typhoon 的函数是编译期符号；换个关键字提前告诉读者语义不同。

```typhoon
fn add(a: int, b: int) -> int {
    a + b
}

# no `->` means the function returns unit (None)
fn log(message: str) {
    print(message);
}

# default argument
fn scale(x: float, factor: float = 1.0) -> float {
    x * factor
}

fn main() {
    print(add(1, 2));            # positional
    print(add(a=1, b=2));        # keyword arguments
    print(scale(2.0));           # uses the default
}
```

- 参数类型**必须**标注（MVP 不做参数类型推断）。
- 参数默认是**不可变**绑定；写成 `fn f(mut x: T)` 才能在函数体内给 `x` 重新赋值。`mut` 只属于函数体内的这个局部绑定，不是函数签名的一部分（不影响调用方，也不参与 `impl Trait for S` 与 trait 签名的比较），没有方法体的 trait 必需方法上不能写 `mut`。`self` 恒为不可变绑定，不能写成 `mut self`（字段经 `self.x = ...` 直接可改）。（RFC-0003 以此取代了参数可随意重新赋值的早期设计。）
- **函数返回值（RFC-0015 §4.5）**：带返回类型的函数返回其函数体的尾表达式（包括末尾不带 `;` 的 `if` / `match` 表达式）；`return` 用于提前返回，末尾显式写 `return x;` 同样合法。省略返回类型（或写 `-> None`）即返回 unit（值写作 `None`），函数体处于丢弃上下文，不能以非 `None` 表达式作尾值；带返回类型的函数若无尾表达式且控制流可到达末尾，一律报 `missing return`（即使返回 `T | None` 也必须显式写尾表达式 `None` 或 `return None;`）。
- 默认值必须是编译期常量表达式。
- 关键字实参在调用点按名字匹配形参，求值顺序仍是书写顺序。

### 3.3 程序结构与入口

- 每个程序必须有 `fn main()`，它是入口；不带参数（命令行参数经 `std.env.args()` 获取，RFC-0006）；不写返回类型（返回 unit），或写成 `fn main() -> Result<None, E>`（RFC-0004，`E` 须实现 `Repr`），其他返回类型报 `` `main` must return nothing or `Result<None, E>` ``。后一种写法让 `?` 一直传播到顶层：返回 `Ok(None)` 时退出码为 0，与不写返回类型时相同；返回 `Err(e)` 时先刷新 stdout，再向 stderr 写 `error: <repr(e)>` 并以退出码 1 退出，与 panic（`panic: <msg>`、退出码 101）区分开，两个后端一致。返回 unit 的 `main` 里不能用 `?`。
- **顶层只允许声明**：`fn`、`struct`、`union` 与 `enum`（都可带一行 `@derive(...)`，见 RFC-0008、RFC-0018）、`impl`、`trait`、`import`、`const`，以及 `extern` 块（可带一行或多行 `@link("...")`，RFC-0007）。**不允许顶层语句**（没有 `if __name__ == "__main__"` 这种东西，也不存在模块级副作用），也不允许顶层 `let` / `let mut`：没有可变的模块级全局状态。
- **`import` 在最前，条目默认私有**（RFC-0005）：一个程序由入口文件与它（传递地）导入的模块组成，`import` 必须写在其他声明之前。顶层的 `fn`、`struct`、`union`、`enum`、`trait`、`const`、`extern` 块与固有 `impl` 里的函数默认只在本模块可见，加 `pub` 才能被其他模块使用；`pub struct` 连同它的全部字段与关键字构造器一起公开，`pub union` / `pub enum` 连同它的全部变体/成员与载荷字段一起公开（没有私有变体；变体/成员不能单独 `import`，要 `import geo.Shape` 再写 `Shape.Circle`），`impl` 块与 trait 方法没有自己的可见性。模块的规则见 3.10。
- **入口是入口模块的 `main`**：只在入口文件里找 `fn main()`，缺失时的诊断指向入口文件，导入的 `main` 不算。其他模块里的 `main` 是普通函数，可见性照常，也不受上面的签名规则约束，所以任何一个模块都可以直接当作入口文件编译运行，运行的是它自己的 `main`。

```typhoon
const PI: float = 3.14159;

fn area(r: float) -> float {
    PI * r * r
}

fn main() {
    print(area(2.0));
}
```

顶层常量用 `const NAME: T = expr` 声明（RFC-0003 以此取代了不带关键字的 `NAME: T = expr`），必须带类型标注，且初始值为常量表达式；它们不是变量，不可赋值，但函数内的 `let` 可以遮蔽同名常量（见 3.4）。常量表达式的短路与运行时一致：比较链在第一个不成立的环节停下，`and` / `or` 在左操作数已决定结果时停下；没有被求值的部分仍做类型检查，但其中的除零、负指数、负移位不算错误。

### 3.4 局部变量与作用域

```typhoon
fn main() {
    let x = 1;              # immutable; infers `int`
    let y: float = 2.0;     # explicit annotation
    let mut total = 0;      # `let mut` may be assigned again
    total += x;
    # x = 2;               # error: cannot assign twice to immutable variable `x`
    # count = 1;           # error: cannot assign to undeclared variable `count`

    # `if` expression initializes a `let` directly
    let sign = if total > 0 { "positive" } else { "other" };

    # deferred initialization: assigned exactly once on every path
    let label: str;
    if total > 0 {
        label = f"{sign}:{total}";
    } else {
        label = sign;
    }

    let x = x + 1;          # shadowing: a new `x`, initialized from the old one
    let (q, mut r) = (7 // 2, 7 % 2);
    r += q;
    print(x, y, total, label, r);
}
```

规则（RFC-0003，取代了此前「首次赋值即声明、函数作用域、不允许遮蔽」三条决定）：

- **显式声明**：局部变量用 `let`（不可变）或 `let mut`（可重新赋值）声明，类型由初值推断，也可以显式标注 `let x: T = v`。裸赋值 `x = v` 只更新已声明的变量；给没有声明过的名字赋值是编译错误（`cannot assign to undeclared variable`），拼错变量名因此不会静默声明一个新变量。函数体内的旧写法 `x: T = v` 报错并提示补上 `let`。
- 类型在声明时**固定**，后续赋值必须是同一类型。
- **块作用域**：函数体、`if` / `else if` / `else`、`while`、`for` 与 `match` 每个分支的 `{ ... }` 都是一个词法作用域，块内声明的变量在 `}` 之后不可见。独立的块语句 `{ ... }` 仍不支持（与字典 / 集合字面量冲突）。
- **遮蔽（shadowing）**：`let` 可以在同一块或内层块里遮蔽已有的局部变量、参数或顶层常量，类型与可变性都可以不同；初值在遮蔽之前求值，`let x = x + 1` 读的是旧的 `x`。常见用法：`let acc = acc` 冻结一个 `let mut`、`let n = len(s)` 这类变换类型的管道、`let hit = hit` 把已经收窄的 `T | None` 锁定为 `T`。
- **绑定级不可变**：`let` 冻结的是变量的绑定槽位及其内联内容——标量、不可变的 `str`、`tuple` 的结构与 `T | None` 槽位。对默认的 GC 堆引用（`struct`、`list`、`bytes`、`dict`、`set`），`let` 只保证变量始终指向同一个对象，对象内容仍可原地修改（`p.x = 1`、`xs[0] = 2`、`b[0] = 65`、`xs.append(3)`、`b.append(66)`、`d[k] = v`、`p.translate(...)`），经 tuple 成员或字段取到的堆对象也一样。没有借用检查器的 GC 语言里，这是编译器能如实兑现的承诺；将来的内联 `@value struct` 会沿用同一条规则冻结其直接字段。
- **延迟初始化与定值分析（definite assignment）**：按分支计算单一值时，可以直接用 `if` 或 `match` 表达式初始化绑定（如 `let v = if c { a } else { b };`、`let v = match x { ... };`，见 3.5、3.10，RFC-0015）。需要跨分支同时初始化多个变量或先执行更复杂控制流时，仍可写带类型标注的 `let [mut] x: T;` 省略初值。编译器保证变量在所有到达其读取点的路径上都已赋值，否则报 `use of possibly-uninitialized variable`——这替代了 Python 的 `UnboundLocalError` 运行时异常；对不可变的 `let` 还保证至多赋值一次：在某条路径可能已经赋过值之后再次赋值，或在循环里初始化循环外声明的不可变变量（循环可能执行多次），都是编译错误。分支汇合时，以 `return` / `break` / `continue` / `panic(...)` / `std.process.exit(...)` 结束的分支不参与汇合。
- **`match` 分支（RFC-0008 §4.4 #2、#4，RFC-0015 §4.7）**：模式绑定（`x`、`mut x`）是只属于该分支的新局部变量，默认不可变，可以遮蔽外层变量，但不能遮蔽可见的顶层常量（`` pattern binding `LIMIT` shadows constant `LIMIT` ``，同名局部变量已经遮蔽了该常量时除外）。每个分支都从 `match` 之前的定值状态出发，因此各分支既可以直接通过尾表达式为 `let v = match x { ... };` 产出值，也可以各自初始化同一个延迟声明的 `let x: T;`；汇合规则与 `if` 相同：所有不发散的分支都赋过值才算已赋值，以 `return` / `break` / `continue` / `panic(...)` / `std.process.exit(...)` 结束的分支不参与汇合，全部分支都发散时整个 `match` 发散。外层变量的 `is None` / `is Ok` 收窄也按同样规则在分支之间求交；循环里分支绑定的同名变量被赋值，不会让外层已收窄的变量失效。
- **元组解构**：声明新变量写 `let (a, mut b) = pair`——必须带括号，每个名字可以单独加 `mut`，可以整体标注 `: tuple<A, B>`，单元素写 `let (a,) = t`，可以跨行；同一模式里不能出现两次同一个名字。更新已有的 `let mut` 变量（或 `list` / `bytes` / `dict` 索引、`struct` 字段目标）仍用同时赋值 `a, b = b, a`，它从不声明新变量：右值先完整求值一次并存入临时值，再从左到右逐个处理目标（RFC-0009 §4.3 #3 依赖这一顺序）。
- **复合赋值（RFC-0011）**：支持语句级的 `+=`、`-=`、`*=`、`/=`、`//=`、`%=`、`**=`、`&=`、`|=`、`^=`、`<<=`、`>>=`（不含逻辑复合运算符，也不能作为表达式或与元组解包混用）。变量目标遵循与普通赋值相同的 `let mut` / `mut` 参数 / `for mut` 与定值初始化规则；指向堆对象的不可变 `let` 绑定允许字段与索引复合赋值（`p.x += 1`、`xs[i] += 1`、`b[i] += 1`、`d[k] += 1`，其中 `bytes` 元素写回超出 `0..256` 时 panic）。目标子表达式按从左到右**精确求值一次**，再读取旧值、求值右操作数并写回。具体 `list<T>` 与 `bytes` 目标的 `+=` 在 v1 报错并提示改用 `.append` / `.extend` 或 `a = a + b`；带 trait 约束的泛型（`<T: Add>`）按分配并重新绑定语义执行。

### 3.5 控制流

```typhoon
fn classify(n: int) -> str {
    if n < 0 {
        "negative"
    } else if n == 0 {
        "zero"
    } else {
        "positive"
    }
}

fn main() {
    let mut i = 0;
    while i < 5 {
        i += 1;
    }

    for i2 in range(10) {       # 0..9
        if i2 % 2 == 0 {
            continue;
        }
        if i2 > 6 {
            break;
        }
    }

    for x in range(0, 10, 2) {  # start, stop, step
        print(x);
    }

    for item in ["a", "b"] {    # iterate any iterable
        print(item);
    }

    let label = if i == 5 { classify(i) } else { "other" };
    print(label);
}
```

**`if` 表达式（RFC-0015 §4.6）**：`if` 既可以作语句，也可以在四个整句位置作为表达式求值——完整的 `let` 初值（`let x = if ...;`）、单变量赋值右值（`x = if ...;`）、`return` 操作数（`return if ...;`），以及块的尾表达式（包括块末尾不带 `;` 的 `if`，如上面的 `classify`）。`if` 表达式不能嵌套在其他表达式内（如函数实参、运算符操作数或条件头；需要先用 `let` 绑定），且作语句的 `if` 后不能接 `.`、`?` 或二元运算符。作为值使用的 `if` 必须有 `else` 分支；有期望类型 `E` 时（函数体尾、带类型标注的 `let`、赋给已有变量、`return`），每个产出值的分支须可赋给 `E`（允许 `T` 加宽为 `T | None`，并遵守 3.1 的非字面量 `None` 规则）；无期望类型时（无标注 `let`），所有产出值的分支必须类型完全相同。以 `return`、`break`、`continue`、内建 `panic(...)` 或 `std.process.exit(...)` 结束的发散分支可与任意值类型并存（无期望类型的 `let` 若全部分支发散则报错）；没有尾表达式的分支不产生值，从不隐式视为 `None`。

`for x in it { ... }` 的循环变量是只属于循环体的新绑定：默认不可变，写成 `for mut x in it` 才能在本轮迭代里给它重新赋值，而重新赋值不影响迭代本身（下一轮照常取下一个值）；循环结束后它不再可见，外层同名变量不受影响，相邻的两个循环可以各自使用 `i`（RFC-0003 以此取代了循环变量属于函数作用域、循环结束后仍可读取的早期设计）。

`range(n)` / `range(a, b)` / `range(a, b, step)` 是语言内建形式，编译为计数循环，**不分配对象**。下一个值越过 `int` 的表示范围时循环结束（与 Python 一致，不回绕成死循环）；步长为 `1` / `-1` 时循环条件已保证不会溢出，生成的代码不带检查，其余步长每轮多一次溢出判断。`for ... in` 作用于 `list`、`str`、`bytes`、`dict`（迭代 key）、`set` 与 `range`。对 `bytes` 迭代按字节产出 `int`（0..=255），每步重读当前长度与数据指针（RFC-0009 §4.3 #5）。对 `str` 迭代按 Unicode 码点进行（整体 O(n)，与按码点索引的 O(n)/次不同），产出长度为 1 的 `str`。MVP 没有 `else` 子句挂在循环上（Python 的 `for...else` 不引入）。

### 3.6 运算符

| 类别 | 运算符 |
|---|---|
| 算术 | `+` `-` `*` `/` `//` `%` `**` |
| 比较 | `==` `!=` `<` `<=` `>` `>=` |
| 身份 | `is` `is not`（用于 `None`、`struct` 与 `bytes` 引用相等，RFC-0009 §4.1 #6；`union` / `enum` 值没有身份，`is` 报错并提示用 `==` 或 `match`，`x is Color.Red` 也不测变体/成员，RFC-0008、RFC-0018）；变体测试 `r is Ok` / `r is not Err`（RFC-0004） |
| 错误传播 | 后缀 `?`（RFC-0004） |
| 逻辑 | `and` `or` `not`（短路求值，操作数必须是 `bool`） |
| 成员 | `in` `not in`（`list` / `dict` / `set` / `str`） |
| 位运算 | `&` `\|` `^` `<<` `>>` `~`（仅整数类型） |
| 复合赋值（语句，RFC-0011） | `+=` `-=` `*=` `/=` `//=` `%=` `**=` `&=` `\|=` `^=` `<<=` `>>=` |

优先级（由低到高，Pratt 解析器按此实现）：

```
or  <  and  <  not  <  comparison/in/is  <  |  <  ^  <  &  <  << >>  <  + -  <  * / // %  <  unary - + ~  <  **  <  call/index/attribute/?
```

- `**` 右结合，其余二元运算符左结合。
- `/` 作用于两个 `int` 时结果是 `float`（Python 语义）；`//` 是整除，结果类型与操作数一致。
- `and` / `or` 的操作数必须是 `bool`，**没有 truthiness**：`if xs {}` 不合法，要写 `if len(xs) > 0 {}`。这是刻意的，避免为每个类型定义「真值」语义。
- 比较链 `a < b < c`（M3）即 `a < b and b < c`，但中间操作数只求值一次、从左到右短路，见 3.10。
- 后缀 `?`（RFC-0004）与调用、索引、属性访问同级，最紧、从左到右：`a.b()?.c` 即 `((a.b())?).c`，`-x?` 即 `-(x?)`，`x ** y?` 即 `x ** (y?)`。`?` 必须与它作用的表达式在同一行，即使在 `()`、`[]` 与表达式 `{}` 内部也是如此，行首不能是 `?`。
- 变体测试 `r is Ok` / `r is Err`（及 `is not`）只能是比较的唯一尾部，`x < r is Ok` 与 `r is Ok is True` 报 ``a variant test cannot be chained``；`r is Ok(1)` 是普通的 `is` 比较，报错并提示改写成 `r == Ok(1)` 或 `r is Ok`。
- 复合赋值（RFC-0011）仅作为语句存在（不能链式写 `a += b += 1` 或嵌入表达式）。用户 `struct` 的复合赋值分派到已有二元 dunder（`__add__`–`__mod__`），12 个 `__i<op>__` 方法名（`__iadd__`–`__irshift__`）保留给将来的原地复合赋值，在 `impl` 或 `trait` 中声明它们会编译报错。`int /= int` 产生 `float` 不能写回 `int`，报错并提示使用 `//=` 或将目标声明为 `float`。

### 3.7 字面量

```typhoon
fn main() {
    let i = 42;                      # int
    let f = 3.14;                    # float
    let s = "double quoted";         # str
    let s2 = 'single quoted';        # str, same type
    let raw = b"GET /\r\n\x00\xff";  # bytes (ASCII + \xNN raw bytes, RFC-0009)
    let msg = f"i={i} f={f:.2f}";    # f-string with format spec
    let t = True;                    # bool
    let n: int | None = None;        # absence (`T | None`, M3)
    let xs: list<int> = [1, 2];
    let d: dict<str, int> = {"a": 1};
    let pair: tuple<int, str> = (1, "a");
    let st: set<int> = {1, 2};
}
```

- 空 `{}` 是空 dict；空 set 用 `set()`。
- f-string 支持 `{expr}` 与 `{expr:spec}`，`spec` 采用 Python 格式迷你语言的子集（MVP：`.Nf`、`d`、`s`）。f-string 在编译期展开为拼接/格式化调用，不做运行时解析。`{expr}` 接受 `print` 能打印的任何值（M3 起包括容器，文本与 `print` 写出的完全一致，即 `repr(x)`；容器里的 struct 要有 `__repr__`），`spec` 只用于标量。
- `bytes` 字面量 `b"..."` / `b'...'` 只允许 ASCII 字符与 `\n` `\t` `\r` `\0` `\\` `\"` `\'` `\xNN`（单个原始字节），禁止非 ASCII 与 `\u{...}`；每次求值分配一个新的可变 `bytes` 对象，不是常量表达式（RFC-0009 §4.2）。
- 数字字面量支持 `_` 分隔符（`1_000_000`）与 `0x` / `0b` / `0o` 前缀。

### 3.8 struct 与 impl

`struct` 只声明数据：字段用注解声明（支持换行或逗号分隔，允许尾逗号），编译器**自动生成关键字构造器**（dataclass 风格）。行为写在独立的 `impl` 块里：第一个参数是 `self`（不标注类型）的是**方法**，在实例上调用（`p.dist()`）；没有 `self`、参数全部标注类型的是**关联函数**，在类型上调用（`Point.origin()`）。（RFC-0001 以此取代了把方法写在 `class` 体内的早期设计。）

```typhoon
struct Point {
    x: float
    y: float
}

impl Point {
    fn origin() -> Self {               # associated function: no `self`
        Self(x=0.0, y=0.0)
    }

    fn dist(self) -> float {
        (self.x * self.x + self.y * self.y) ** 0.5
    }

    fn translate(self, dx: float, dy: float) {
        self.x += dx;
        self.y += dy;
    }
}

fn main() {
    let p = Point(x=3.0, y=4.0);     # generated keyword constructor
    print(p.dist(), Point.origin().x);
}
```

- 构造器**只接受关键字实参**，顺序无关，缺一不可（有默认值的字段可省略）。
- 字段可以带默认值：`count: int = 0`。
- `struct` 体内只有字段：写 `fn` 报 `methods cannot be declared inside a struct body` 并提示移进 `impl Name { ... }`；`struct Name(T) { ... }` 式的括号列表报错（派生用 `@derive(...)`，实现 trait 用 `impl Trait for Name`，见 3.11）。`class` 不是关键字：`class Name` 报 `unknown keyword class` 并提示改用 `struct`，单独的 `class` 是普通名字。
- 一个 `struct` 可以有多个 `impl` 块，与 `struct` 的先后顺序无关，检查前合并成一组成员。固有 `impl S` 必须写在声明 `S` 的模块里，`impl Trait for S` 遵循孤儿规则（3.10，RFC-0005）；`impl Shape for int` 这种给内建类型补的实现报错，`impl X for S` 里的 `X` 是 struct 时报 `inheritance is not supported`——**没有继承**（M3 起为既定决定）。
- **`Self`**：在 `impl` 块里，`Self` 在类型位置指代目标 struct（泛型时是 `Name<T1, ...>`），在表达式位置可以构造（`Self(x=1)`）与调用关联函数（`Self.origin()`）；`impl` 与 trait 之外不能写 `Self`，trait 默认方法体里的 `Self` 不能构造（见 3.11）。
- **调用规则**：方法只能在实例上调用，`Point.dist(p)` 报错并提示 `p.dist()`；关联函数只能在类型上调用，`p.origin()` 报错。泛型 struct 的关联函数从实参或期望类型推断类型实参（`let s: Stack<int> = Stack.empty()`），推不出来时显式写 `Stack<int>.empty()`（见 3.9）。struct 名单独出现在值的位置（`let x = Point`）报 `struct Point is a type, not a value`。
- **一个成员名只有一个含义**：字段、方法、关联函数、`@derive` 生成的方法、`impl Trait for S` 里写的方法，以及没有覆盖、从 trait 带进来的默认方法，共享同一个扁平命名空间，重名即报错（规则见 3.11）。
- 方法不能有自己的类型参数（`fn f<U>`），`self` 只能是第一个参数；运算符 dunder（`__add__` 等）必须是方法。
- 没有 `__init__` 自定义钩子；需要校验逻辑时写关联函数 `fn new(...) -> Self { ... }`。
- 实例是引用类型，分配在 GC 堆上；字段全是标量时用 `ty_alloc_atomic` 分配，GC 不扫描该块。
- **`union` 与纯 `enum`**（RFC-0008、RFC-0018）：`union` 变体写作 `Color.Red`、`Token.Int(42)`（位置实参）、`Shape.Circle(r=1.0)`（关键字实参，顺序无关），单元变体不带 `()`；变体只能经由类型访问，载荷字段不是成员（取出要等 `match`）。纯 `enum` 不带载荷与泛型，支持纯标签或可选固定底层类型 `: int` / `: str`（全员显式 `const` 初始值、值唯一、不隐式互转，运行时恒为 0-based `i32` 序数），惰性提供只读属性 `.name`/`.ordinal` 与关联函数 `values()`/`from_name(str)`，带底层类型时额外提供 `.value` 与 `from_value(B)`（这 6 个名字在纯 `enum` 扁平命名空间中均保留）。`impl` / `impl Trait for` 与 struct 规则相同（可写 `Self.Red` / `Self.from_value(...)`）；变体/成员名进入扁平命名空间，与方法重名报错；均为值类型，无字段赋值，见 3.11、4.1、4.2。

**M2 提前放开的可空 struct 引用。** 第 3.10 节把 `T | None` 排在 M3，但没有它就写不出自引用的数据结构（binary-trees 的 `Node`），所以 M2 提前实现了它的一个切片：**仅 struct 类型**可以写成 `C | None`，可出现在字段、参数、返回值与局部变量上，表示一个可能为空的指针；`None` 字面量可以赋给它，`C` 可以隐式加宽为 `C | None`（两者都是一个指针）。收窄靠 `is None` / `is not None`（前面可以有任意个 `not`）：`if x is None { ... } else { ... }` 与 `if x is None { return; }` 之后的早返回形式都能收窄——`if` 的各分支合并时只保留所有**不发散**的分支都成立的收窄，以 `return`、`break`、`continue` 或 `panic(...)` 结束的分支不参与合并；`while` 的条件收窄循环体，推导式的 `if` 子句收窄其后的子句与元素；`and` / `or` 的操作数之间不收窄。循环体若给该局部重新赋值（含嵌套块；循环体里用 `let` 或 `for` 遮蔽的同名新变量不算，RFC-0003）会丢弃收窄结果，而且循环条件、循环体与循环之后三处都按丢弃后的状态检查——条件在每轮之后重新求值，循环体也可能执行零次或多次。未收窄就把 `C | None` 当 `C` 用是编译错误。

**`is Ok` / `is Err` 收窄（RFC-0004）。** 同一套机制也作用于 `Result<T, E>`：声明类型为 `Result<T, E>` 的局部（参数、`let`、`for` 变量、推导式变量）在 `r is Ok` 成立的区域里读作 `T`，在 `r is Err` 成立的区域里读作 `E`（作方法接收者时也一样），`is not` 与 `not` 交换两边。一个局部同时只有一种收窄状态（非 `None`、`Ok`、`Err` 之一），而且只作用于局部**声明类型**的最外一层：`Result<T, E> | None` 经 `is not None` 后读作 `Result<T, E>`，要再测它的变体须先绑定新局部（`let inner = x`）再测；对已收窄的局部写 `is None` / `is Ok` 测的仍是声明的那一层，失败时诊断会给出这条提示。字段、索引与调用可以测试，但不收窄；任何赋值都丢弃收窄。M3 起任何 `T` 都可以写成 `T | None`（`int | None` 等，见 3.10），除此之外的联合类型一律报错。

**M2 不提供的两件事。** `print(obj)` 与 `obj == obj` 都报错：前者提示「显式格式化字段」，后者提示「用 `is` 比较身份」。两者都要等 M3 的 repr / eq 协议定下来——一旦定了，容器的 repr 与相等性也要跟着走同一套规则，现在草率给一个 `Point(x=1.0)` 式的默认实现，将来会成为兼容性包袱。`obj is obj` 一直可用。M3 用 3.11 的 `Eq` / `Repr`（及其派生）解决了这两件事：struct 有了 `__repr__` / `__eq__`（`@derive` 生成或手写）才能打印 / 比较。

### 3.9 泛型

采用尖括号形参列表（Rust / C# / TypeScript 风格），而不是 Python 的方括号写法，实现方式是**单态化**。

```typhoon
fn max<T>(a: T, b: T) -> T {
    if a > b { a } else { b }
}

struct Stack<T> {
    items: list<T>
}

impl<T> Stack<T> {
    fn empty() -> Self {
        Self(items=[])
    }

    fn push(self, value: T) {
        self.items.append(value);
    }

    fn pop(self) -> T {
        self.items.pop()
    }
}

fn main() {
    print(max(1, 3));            # T inferred as int
    print(max<float>(2.5, 1.5)); # explicit instantiation
    let s: Stack<int> = Stack.empty();   # T inferred from the expected type
    s.push(1);
    let names = Stack<str>.empty();  # explicit type arguments on the struct
    names.push("a");
}
```

**为什么是尖括号，以及如何消歧**

1. **理由**：在 typhoon 里 `[]` 只表示索引，类型实参与值索引在视觉上彻底分开，读代码时不必先判断方括号里装的是值还是类型。Python 用方括号是因为它的泛型本质上是运行时的 `__class_getitem__` 调用（PEP 585 / PEP 695 都建立在这个机制上），而 typhoon 的类型是编译期实体，没有理由沿用这个历史包袱。
2. **类型上下文无歧义**：在 `:` 之后的注解、`->` 之后、`<...>` 内部、`struct Name` 之后、`impl` 之后、`fn name` 之后这些位置，`<` 一律开启类型实参列表，不存在与小于号的歧义。
3. **表达式上下文采用 C# 规则**：遇到 `标识符 <` 时先推测性地（speculatively）按类型实参列表解析，只有当列表整体能解析为类型、且配对的 `>` 后面紧跟 `(` 时，才判定为泛型调用；`标识符` 是单独的名字、`>` 后面紧跟 `.名字(` 时，判定为关联函数调用 `Stack<int>.empty()`（`.` 不能开始 `>` 的右操作数，两种读法都不与比较冲突）；否则回退按比较运算解析。推论是 `a < b > (c)` 会被读成泛型调用 `a<b>(c)`；要表达比较请加括号写 `(a < b) > c`，或把左边的名字括起来写 `(a) < b > (c)`——括号括起的表达式不是标识符，即使里面只有一个名字（`obj.attr <` 以名字结尾，仍按本条处理）。MVP 不支持比较链，M3 引入比较链时沿用同一条规则。
4. **词法与嵌套**：词法器照常产出 `>>`、`>=`、`>>=` 这些复合 token；parser 在关闭嵌套的类型实参列表（如 `dict<str, list<int>>` 或 `let xs: list<list<int>>=[]`）时按需把 `>>` 拆成 `>` + `>`、把 `>=` 拆成 `>` + `=`、把 `>>=` 拆成 `>` + `>=`（再拆成 `>` + `=`）。这是 C++ / Java / Rust 解析器的标准做法，也是坚持手写 parser 的又一个理由。

- 类型实参可由实参推断，也可显式写 `f<int>(...)`；泛型 struct 的关联函数同样从实参或期望类型推断，或者显式写 `Stack<int>.empty()`。
- 泛型 struct 的 `impl` 写作 `impl<A> Stack<A> { ... }`：按位置原样套用 struct 的全部类型参数（名字可以不同），每个参数的约束与 struct 声明的一致（缺了约束时，主标注指向 `impl` 头，次标注指向 `struct` 头）。`impl Stack<int>` 这种特化 impl 与带额外约束的条件 impl 不支持。
- MVP **没有约束语法**（`T: Comparable`）：对 `T` 使用了某个运算符时，在单态化后检查该具体类型是否支持；错误信息里附带实例化栈。这一模板语义在 M3 引入约束语法（`fn f<T: Ord>`，见 3.11）后仍保留给未加约束的 `T`。

### 3.10 分阶段引入的语法

| 特性 | 语法 | 里程碑 |
|---|---|---|
| 推导式 | `[x * x for x in xs if x > 0]`、dict/set 推导式 | M3 |
| 可选类型 | `T \| None`，配合 `is None` / `is not None` 做流敏感收窄 | M3 |
| 比较链 | `a < b < c` | M3 |
| 错误处理 | `Result<T, E>`、`Ok(x)` / `Err(e)`、后缀 `?`、`is Ok` / `is Err`（RFC-0004，取代 `try` / `except E as e` / `finally` / `raise`，这四个词仍是保留字） | M4（已提前实现） |
| 模块 | `import a.b`（绑定 `b`）、`import a.b as x`、`import a.b.Item`（导入一个 `pub` 条目）；`from foo import bar` 写作 `import foo.bar`（RFC-0005） | M4（已提前实现） |
| C FFI | `@link("...")` 与 `extern Name { fn ... }` 具名外部块，调用写作 `Name.f(...)`（RFC-0007，仅原生后端） | M4（已实现） |
| `union`、`enum` 与模式匹配 | `union U { A, B(int), C(x: int) }`（带标签和类型）、`enum E { Red, Green }` / `enum S: int { Success = 200 }`（纯枚举及可选 `: int`/`: str` 底层值，RFC-0018）、`match x { P => { ... } }`（语句与整句位置表达式，RFC-0008、RFC-0015 §4.7）；`union` 与 `enum` 是硬关键字，`case` 保留并报 `` `case` is not used in `match` `` | B1（已实现：非泛型与泛型 `union`、纯 `enum` 含 `: int`/`: str` 底层值与内建成员、`match` 语句/表达式及三档 `dict`/`set` 键，见 3.4、3.8、3.11、4.1 与 4.5） |

```typhoon
# M3
fn find(xs: list<int>, target: int) -> int | None {
    for i in range(len(xs)) {
        if xs[i] == target {
            return i;
        }
    }
    None
}

fn main() {
    let r = find([1, 2, 3], 2);
    if r is None {
        print("not found");
    } else {
        print(r);        # here `r` is narrowed to int
    }
}
```

```typhoon
# B1 (`union` and `match` expressions: RFC-0008 + RFC-0015 §4.7 + RFC-0018)
union Shape {
    Point
    Circle(float)
    Rect(w: float, h: float)
}

impl Shape {
    fn area(self) -> float {
        match self {
            Shape.Point => { 0.0 }
            Shape.Circle(r) => { 3.14159 * r * r }
            Shape.Rect(w=w, h=h) => { w * h }
        }
    }
}

fn main() {
    for s in [Shape.Point, Shape.Circle(2.0), Shape.Rect(w=3.0, h=3.0)] {
        let kind = match s {
            Shape.Point => { "point" }
            _ => { "solid" }
        };
        print(f"{kind} {s.area():.2f}");
    }
}
```

**`match` 表达式（RFC-0015 §4.7）**：`match` 除作语句外，也可在 3.5 节列出的同一组整句位置（`let` 初值、单变量赋值、`return` 操作数与块尾）作为表达式求值：各分支体 `Pattern => { ... }` 的尾表达式即该分支的值。在 `let kind = match s { ... };` 中，末尾 `;` 结束外层 `let`；作语句时位于块末尾且不带 `;` 的 `match` 继承块的求值上下文（如上面的 `Shape.area`）。类型检查、发散分支、穷尽性与可达性、收窄与定值汇合规则均与 `if` 表达式一致；分支简写 `Pat => expr,` 与嵌套在其他表达式内的 `match` 留给后续 RFC。

**M3 已落地的语义。**

- **可选类型 `T | None`**（RFC-0018 §4.2 #4）：任何 `T` 都可以写成 `T | None`（`T | None | None` 即 `T | None`），`|` 仅用于构造可选类型，除此之外的写法一律报错（其他和类型请声明名义 `union`）。表示不装箱：引用类型（`str`、`list<T>`、struct）用空指针表示 `None`，与 `T` 同一布局；值类型（`int`、`float`、`bool`、tuple）是按值传递的 `{ tag: i8, T }` 对（wasm 上展开为标签加载荷的局部变量）。`T` 隐式加宽为 `T | None`，`None` 可赋给 `T | None`；收窄规则沿用 3.8 节（`if` 内与早返回形式，`and` / `or` 与循环不泄漏，重新赋值即丢弃），推导式的 `if` 子句同样收窄其后的子句与元素。未收窄就当 `T` 用是编译错误；`x == None` 报错并提示改用 `is None`；`T | None` 与 `T` 之间的 `==` 会先加宽 `T`。`print` / f-string 打印值或 `None`。
- **比较链**：`a < b < c` 即 `a < b and b < c`，但中间操作数只求值一次（必要时存入隐藏临时变量），从左到右短路；每一环按单个比较的规则检查（`==` `!=` `<` `<=` `>` `>=` `is` `is not` `in` `not in`），整条链不收窄。与 Python 一致，`x in y` / `x not in y` 先求值 `x` 再求值 `y`（单独使用或作为链中一环都如此）。`a < b > (c)` 仍按 3.9 节第 3 条读作泛型调用。
- **列表推导式**：`[expr for x in it if cond ...]`，`for` / `if` 子句任意多个，可迭代对象与 `for` 语句相同（`range(...)`、`list<T>`、`str`、`bytes`、`dict`、`set`）。推导式变量与 `for` 的循环变量一样是不可变的新绑定（不能写 `mut`），作用域限于推导式本身：与外层变量或常量同名时只在推导式内部遮蔽它，外层绑定的值不受影响，推导式结束后名字恢复指向外层变量。降低为普通的循环加 `append`；只有一个 `for` 子句、没有 `if`，且遍历 `list`、`str`、`bytes` 或步长为字面量的 `range` 时，结果按最终长度一次分配。
- **`dict<K, V>` 与 `set<T>`**：key（以及 set 的元素）是 `int`、`bool`、`str`、由它们组成的扁平 tuple，或实现了 3.11 的 `Hash`（因而也实现 `Eq`）的 struct、`union` 或纯 `enum`——必须用 `@derive(Hash)`（或纯 `enum` 内建 `Hash`）或 `impl Hash for T` **实现** `Hash`，只在固有 `impl` 里写 dunder 不算，泛型实例与带 `T: Hash` 约束的类型参数同样可以。`float` 不实现 `Hash`；含 struct / `union` / `enum` 成员的 tuple 与 `T | None` 作 key 报错。迭代顺序就是插入顺序（CPython 3.7+ 的紧凑 dict），两个后端逐字节一致：覆盖已有 key 保留原位置，删除后再插入排到末尾。`{}` 是空 dict、`set()` 是空 set，两者都需要期望类型（与 `[]` 相同）；`dict()` 等同 `{}`。`d[k]` 缺 key 时 panic（`key not found: <key 的 repr>`；没有 `__repr__` 的 struct / `union` 写作 `<Name object>`），`k in d`、`len`、`d.get(k, default)`、`d.pop(k)` / `d.pop(k, default)`、`keys()` / `values()` / `items()`（返回新的 `list`）；`d.get(k)` 即 `d.get(k, None)`，默认值只能放进 `V | None` 时结果类型为 `V | None`，需要收窄。`set` 有 `add` / `remove`（缺失 panic）/ `discard`。`for k in d`、`for x in s` 与 `sorted(d)` 遍历 key 的快照，循环体内修改容器是良定义的。`print`、f-string 与 `str(x)` 输出 `{"a": 1}`、`{1, 2}`，空 set 输出 `set()`。dict / set 的 `==` 暂不支持。**与 Python 的已知差异**：`d[k] = v` 先求值 `d`、`k` 再求值 `v`（与 `xs[i] = v` 相同），Python 是先求值 `v`。
- **dict / set 推导式**：`{k: v for x in it if cond ...}` 与 `{e for x in it ...}`，子句、作用域与遮蔽规则与列表推导式完全相同；元素 / key 必须满足上面的 key 规则，dict 推导式先求值 key 再求值 value，重复的 key 保留最后一个 value。所有推导式与 `for` 语句一样可以遍历 dict（key）与 set。
- **`sorted(xs)`**：返回新 list，稳定排序；元素为 `int`、`float`、`bool`、`str` 或它们的扁平 tuple（按成员逐个比较，由运行时排序），或任何其他实现了 `Ord` 的类型——有 `__lt__` / `__eq__` 的 struct、含这种 struct 的 tuple（见 3.11，单态化的归并排序，只调用 `__lt__`）；也接受 set 与 dict（排序其 key）。`float` 按 `<` 排序，NaN 排在最后。
- **`str` 切片 `s[a:b]`**：见第 9 节第 5 条。
- **`Result<T, E>` 与 `?`（RFC-0004）**：内建的值类型，两个类型实参都可以是 `None`；`Result` 这个名字保留给它，用作值报 `` `Result` is a type, not a value ``。`Ok(x)` / `Err(e)` 只接受一个位置实参，按期望的 `Result<T, E>` 检查载荷（标注、赋值、参数、`return`、容器元素、`==` 的另一侧、`in` 的左侧、`?` 的操作数），没有期望类型时报 ``cannot infer the error type of `Ok(...)` ``（与 `[]` 相同）；它们不是常量表达式。`T` 不会隐式包装成 `Result<T, E>`（`return 5;` 提示 ``wrap it: `return Ok(5);` ``）。`expr?` 作用于 `Result<T, E>` 时要求所在函数返回 `Result<U, E>` 且 `E` 完全相同，`Err` 原样返回；作用于 `T | None` 时要求函数返回 `U | None`，`None` 原样返回；两者之间从不自动转换。`?` 经由普通的返回路径退出，没有展开（unwinding），在比较链与推导式里同样可用（推导式里的 `?` 从外层函数返回）。内建方法 `is_ok` / `is_err` / `unwrap` / `expect(msg)` / `unwrap_or(default)` / `unwrap_err`，后三种失败时 panic，消息带另一侧载荷的 `repr`（因此要求它实现 `Repr`）。`None` 载荷不能绑定到变量（``cannot declare `x` with type `None` ``），只能作表达式语句或返回 unit 的函数里 `return` 的操作数——此时操作数会被求值。

**模块与 `import`（RFC-0005，M4 已提前实现）。**

```typhoon
# geo.ty
pub struct Point {
    x: float
    y: float
}

pub fn norm(p: Point) -> float {
    (p.x * p.x + p.y * p.y) ** 0.5
}
```

```typhoon
# main.ty
import geo;
import geo.Point;

fn main() {
    print(geo.norm(Point(x=3.0, y=4.0)));    # 5.0
}
```

- **文件即模块**：入口文件所在的目录是根，模块 `a.b` 就是文件 `<root>/a/b.ty`，与导入它的文件在哪里无关；`a.ty` 与目录 `a/` 可以并存，没有 `__init__.ty`。`import x.y.z` 在文件 `x/y/z.ty` 存在时导入这个模块，否则在 `x/y.ty` 存在时导入它的 `pub` 条目 `z`（方法与关联函数不能导入）。一个路径只有一种含义：模块文件 `F.ty`（入口文件也一样）不能声明与文件 `F/c.ty` 同名的顶层条目 `c`。文件只经由目录列表查找、按字节比较大小写，所以在 macOS 上能编译的程序在 Linux 上也能编译；首段 `std` 是标准库（RFC-0006、RFC-0012）：`std.*` 按模块优先依次在编译器内嵌的源码标准库表（`crates/std-sources/std/*.ty`）和虚拟标准库表里查找，绝不读取用户目录下的 `std.ty` 或 `std/`；路径段不能是关键字、`self` / `Self` 或内建 trait 名。`from ... import`、`import a, b`、通配符、相对导入与函数体里的 `import` 都各有专门的诊断。
- **导入图**：从入口文件出发，按源码顺序深度优先、后序加载，每个模块只读一次；依赖先于使用者，入口模块最后。这个顺序决定常量求值、诊断与函数生成的顺序，输出因而确定；模块顶层只有声明，所以没有模块初始化代码。导入不能成环，环报 `import cycle: main -> a -> b -> a` 并标出其中每一个 `import`；入口模块可以从任何模块到达，所以导入它（或它的条目）总是成环，并附注 `the entry module cannot be imported`。
- **名字**：每个模块一个命名空间，本模块的声明与导入绑定不能重名（提示用 `as` 改名）。条目导入绑定的名字与本模块声明的条目完全一样，可以被局部遮蔽；在值位置与调用位置按「局部 → 当前模块命名空间（函数、struct、常量、模块别名）→ 内建」解析（RFC-0005 §4.3 #3、RFC-0009 §4.6 #4、RFC-0010 §4.12 #2），因此与内建同名的常量也会遮蔽对应内建并报错（不会回退到内建）；模块导入绑定的别名只能以 `alias.Item` 的形式使用，`geo` 单独作值报 ``module `geo` is not a value``，局部变量、参数、循环变量与类型参数也不能与模块别名同名，所以 `x.y` 的含义从不取决于局部变量；类型位置上内建类型名先于模块的名字，有 `import str` 时 `let s: str` 仍是内建的 `str`。`const` 的初始值可以使用导入模块的可见常量（`const TAU: float = 2.0 * geo.PI`）。
- **函数体在声明处解析名字**：函数与方法体、trait 默认方法（包括复制进实现者的副本）、模板泛型的每个实例、字段与参数的默认值，都在声明它们的模块里解析名字、检查可见性，与使用处或实例化处的名字无关：别的模块实现 trait 时，默认方法照样能调用 trait 所在模块的私有辅助函数，实现者模块里的同名条目也不会捕获它。
- **可见性**：使用别的模块的私有条目报错，如 ``constant `FEE` is private to module `bank` ``，并提示 ``mark it `pub` ``。trait 方法的可见性随 trait（不需要导入 trait 就能调用它的方法，只有在约束与 `impl` 头里提到 trait 时才要写 `geo.Shape` 或导入它）；内建 trait 的方法与全部派生方法处处可见。字段的可见性就是 struct 的可见性，固有 `impl` 里的 `pub` 方法也只在能看见 struct 的模块里可用：别的模块的模板拿到一个私有 struct 时，读写它的字段、调用它的 `pub` 方法都报错（如 ``field `n` of `Secret` is private to module `main` ``），经由可见 trait 分派的方法照常可用。运算符与 `print` / `hash` / `sorted` 等内建函数调用的 dunder 方法在使用处同样必须可见：固有 `impl` 里不带 `pub` 的 `__mul__` 让 `v * 2.0` 在别的模块里报错。`pub` 条目的接口（参数与返回类型、泛型约束、`pub struct` 的字段类型、`pub trait` 的方法签名、`pub const` 的类型）不能提到私有的 struct 或 trait。没有再导出：`pub import` 报错，一个模块的导入绑定对其他模块不可见，所以每个公开条目只有一条路径。
- **跨模块的 `impl`**：固有 `impl S` 必须写在声明 `S` 的模块里；`impl Trait for S` 遵循孤儿规则，`Trait` 与 `S` 至少有一个声明在当前模块，所以给别的模块的 struct 实现内建 trait 只能在那个模块里做。`S` 的全部 dunder 方法都必须来自 `S` 的模块（派生、固有 `impl` 或那里的 `impl Trait for S`），因此一个 struct 怎么打印、比较、哈希只由它自己的模块决定。成员命名空间（3.8）与重复实现在整个程序范围内检查。
- **显示名与运行时文本**：诊断里与主标签同一模块的 struct / trait 用裸名，其他模块的用完整路径（`geo.shapes.Circle`），所以单文件程序的诊断不变；运行时文本（派生的 `Repr` 与 `<Point object>`）在两个后端都只用裸名。两个模块里的同名 struct 是不同的类型。
- **工具**：`typhoon build` / `run` / `emit-ir` / `check` 都以入口文件的路径编译整个程序（一个 `.ll`、一次 `clang`，或一个 wasm 模块），单文件程序的 LLVM IR 与 wasm 输出逐字节不变。playground 经由 `typhoon-loader` + `MemoryProvider` 编译单个用户文件：虚拟与可移植的源码 `std.*` 导入照常可用（RFC-0006 §4.10、RFC-0012 §4.7），原生专用 `std` 模块在编译期报错，遇到其他非 `std` `import` 时报 ``the playground compiles a single file; `import` needs the command-line compiler``。

### 3.11 trait 与运算符重载（M3，2026-10-12 决定，同日实现）

类型抽象采用**名义 trait**：一个类型满足某个 trait，当且仅当它显式实现了这一点，「恰好有同名方法」不算。**不引入继承。** 运算符重载通过 dunder 方法实现，**静态分派**。struct 用 `@derive(...)` 让编译器派生内建 trait，用 `impl Trait for S { ... }` 手写实现（RFC-0001）。这取代了 2026-10-12 参照 Mojo 定下的括号 trait 列表 `class C(T1, T2)`：括号读起来像 Python 的继承；派生与手写实现混在一起，把 `__eq__` 拼错会静默退回派生的实现；独立的 `impl` 块也给关联函数与将来的条件实现留出了位置。

```typhoon
trait Shape {
    fn area(self) -> float;                # required: no body
    fn describe(self) -> str {            # default implementation, may be overridden
        f"area {self.area()}"
    }
}

struct Circle {                           # pure data: behavior lives in `impl` blocks
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        3.14159 * self.r * self.r
    }
}

fn total_area<T: Shape>(xs: list<T>) -> float {  # checked once, here
    let mut s = 0.0;
    for x in xs {
        s += x.area();
    }
    s
}

@derive(Eq, Ord, Hash, Repr)               # no method written -> derived field-wise
struct Point {
    x: int
    y: int
}

@derive(Repr)
struct Vec {
    x: float
    y: float
}

impl Vec {
    fn __mul__(self, k: float) -> Vec {    # `v * 2.0`; the operand follows the signature
        Vec(x=self.x * k, y=self.y * k)
    }
}

fn main() {
    print(total_area([Circle(r=1.0), Circle(r=2.0)]));
    let p = Point(x=1, y=2);
    print(p, p == Point(x=1, y=2), p < Point(x=1, y=3));   # Point(x=1, y=2) True True
    print([p], Vec(x=1.0, y=2.0) * 2.0);    # [Point(x=1, y=2)] Vec(x=2.0, y=4.0)
    let seen: set<Point> = {p, Point(x=1, y=2), Point(x=0, y=5)};  # a key through Hash + Eq
    print(len(seen), Point(x=0, y=5) in seen, sorted(seen));  # 2 True [Point(x=0, y=5), Point(x=1, y=2)]
    print(f"seen = {seen}");               # seen = {Point(x=1, y=2), Point(x=0, y=5)}
}
```

（等效的完整用例收在 `tests/run/traits_design_example.ty`，两个后端都跑。）

**trait 与实现**

1. `trait Name { ... }` 声明一组方法签名：没有方法体的是必需方法，同行紧跟 `{ ... }` 方法体的是默认实现（`impl Trait for S` 里可以覆盖）。签名里用 `Self` 指代实现类型，如 `fn __eq__(self, other: Self) -> bool`；`impl` 块里同样可以写 `Self`。trait 方法必须以 `self` 开头，trait 没有字段、不能带类型参数。**默认方法在 trait 定义处检查一次**：`Self` 是一个只拥有该 trait 方法的不透明类型（不能构造，`Self(...)` 报错）；检查通过后，它被复制进每个实现了该 trait 却没有覆盖它的 struct；副本仍在 trait 所在的模块里解析名字（3.10，RFC-0005）。
2. `impl T1 for C { ... }` 声明 `C` 实现 `T1`；泛型 struct 写作 `impl<T> Sized for Stack<T> { ... }`（类型参数规则同 3.9）。块里只能写 `T1` 声明过的方法，每个都以 `self` 开头——拼错或多写的名字立即报错（`__qe__ is not a method of the trait Eq`），不会变成普通方法；必需方法必须写在这个块里，没有覆盖的默认方法被带进 `C`，空块 `impl T1 for C {}` 即全部采用默认实现。编译器检查签名一致——把 `Self` 换成 `C` 之后，`self` 之外的参数类型逐个相同、返回类型相同（参数名与默认值不比较）；缺失或不匹配时报错并指出是哪个 trait 的哪个方法。`T1` 是 struct 时报 `inheritance is not supported`，是未知名字时报 `cannot find trait`；同一个 trait 对同一个 struct 只能实现一次。实现 `Ord` 或 `Hash`（派生或手写）必须同时实现 `Eq`。不加约束的泛型 struct 在每个实例上检查一致性（模板语义，错误带实例化栈）。
   **成员命名空间**：字段、方法、关联函数、派生方法、trait 方法与带进来的默认方法共享一个扁平命名空间（3.8）。固有 `impl` 里的 `describe` 与 `impl Shape for S {}` 带进来的默认 `describe` 冲突，提示把它移进 `impl Shape for S { ... }` 去覆盖；两个 trait 声明了同名方法（必需或默认）时，同一个 struct 不能同时实现它们——用户 trait 要求 `__eq__`、struct 又实现了 `Eq` 也是这种情形。这取代了早先「已有同名方法就静默跳过默认方法」的规则。
3. **泛型约束与「检查型」泛型**：`fn f<T: Shape>(...)`、`struct Box<T: Repr>`，多个约束写 `T: Eq + Hash`。规则按**整个条目**（一个泛型函数，或一个泛型 struct 连同它全部 `impl` 块里的方法与关联函数）划分：
   - 条目里**至少有一个类型参数带约束**，它就在**定义处检查一次**，此时**所有**类型参数都是不透明类型。带约束的 `T` 恰好支持约束提供的能力：约束 trait 的方法（方法调用语法），以及内建约束对应的运算符与内建函数（`Eq`：`==` `!=` `in`；`Ord`：`<` `<=` `>` `>=`、两参数的 `min` / `max`；`Hash`：`hash(x)`；`Repr`：`print`、f-string、`str`、`repr`；`Add` 等：对应运算符），`Ord` / `Hash` 蕴含 `Eq`。通过约束调用方法（含 trait 默认方法体里对 `self` 的调用）**只能按位置传参**：第 2 条不比较参数名，实现可以给参数起不同的名字，`int` 等内建类型的 dunder 则根本没有参数名，所以 `x.sub(a=10, b=1)` 在定义处就报错；具体类型上的调用照常使用该方法自己的参数名。同一条目里**不带约束的 `T`** 只能传参、赋值、返回、放进容器（`list<T>`、`T | None` 等）。对不透明 `T` 写 `is`、对裸 `T` 写 `is None` 都报错（`T` 可能是 `int`，没有身份）。条目内部调用的其他泛型按它们自己的约束检查（调用模板泛型时，用不透明的 `T` 检查其函数体）。这次检查产生的实例全部丢弃，不进入 codegen；条目随后照常单态化。检查出错的条目只在定义处报一次，之后对它的调用不再报错。
   - **一个约束都没有**的条目保持 3.9 的模板语义（单态化之后再检查），已有泛型代码不受影响。
   - 调用处与实例化处检查每个类型实参是否实现了对应约束：struct 必须用 `@derive` 或 `impl Trait for S` **实现**了该 trait（只在固有 `impl` 里写了 dunder 方法不算）；内建类型按下文的表格。两种写法都单态化，零运行时开销。
4. **只有静态分派**：trait 只能用作泛型约束，不能作为值的类型（`list<Shape>` 报 `the trait Shape cannot be used as a type`）。带虚表的 trait 对象等出现真实需求时再设计。
5. **M3 不做**：给内建类型补实现（`impl Shape for int`）、特化 impl（`impl Stack<int>`）与条件 impl（`impl<T: Eq> Eq for Box<T>`）、用户 trait 之间的继承（supertrait）、关联类型、泛型 trait（`trait Into<T>`）、泛型方法、反射运算符。跨模块给已有 struct 实现 trait 由孤儿规则决定（3.10，RFC-0005）：`Trait` 或 `S` 声明在当前模块即可，所以一个模块可以为别的模块的 struct 实现自己的 trait。

**运算符与内建 trait**

| 内建 trait | 方法 | 启用的语法与能力 |
|---|---|---|
| `Eq` | `__eq__(self, other: Self) -> bool` | `==`、`!=`（恒为 `not __eq__`；定义 `__ne__` 是错误）、`list` 的 `in`、容器的 `==` |
| `Ord` | `__lt__(self, other: Self) -> bool`，要求同时实现 `Eq` | `<`；`a > b` 即 `b < a`，`a <= b` 即 `not (b < a)`，`a >= b` 即 `not (a < b)`；两参数的 `min` / `max`；`sorted` |
| `Hash` | `__hash__(self) -> int`，要求同时实现 `Eq` | `hash(x)`；作为 `dict` 的 key、`set` 的元素（须实现，见下方「struct 作为 key」） |
| `Repr` | `__repr__(self) -> str` | `print(obj)`、f-string `{obj}`、`str(obj)`、`repr(obj)`、在容器里显示 |
| `Add` / `Sub` / `Mul` | `__add__` / `__sub__` / `__mul__(self, other: Self) -> Self` | `+` / `-` / `*` |
| `Div` / `FloorDiv` / `Mod` | `__truediv__` / `__floordiv__` / `__mod__(self, other: Self) -> Self` | `/` / `//` / `%` |
| `Neg` | `__neg__(self) -> Self` | 一元 `-x` |

- **在具体类型上，运算符只看 dunder 方法是否存在**（写在固有 `impl` 还是 `impl Add for S` 里都行）：`a + b`（`a` 是 struct）直接编译成对 `a.__add__(b)` 的调用，`b` 按方法的参数类型检查，所以 `fn __mul__(self, k: float) -> Vec` 可以支持 `v * 2.0`、`fn __eq__(self, other: float) -> bool` 可以支持 `c == 40.0`。比较的改写保持操作数从左到右求值，而且只用于 struct：内建类型上的 `<=` / `>=` 直接比较，tuple 像 Python 一样由第一对不相等的成员决定（全部相等时 `<=` / `>=` 成立），所以成员里有 NaN 时也不会把 `a <= b` 算成 `not (b < a)`；比较链 `a < b < c` 照常只求值中间操作数一次。没有反射运算符：`2.0 * v` 是类型错误（不会去找 `__rmul__`）。在内建类型上以方法调用语法写 dunder，`(3).__lt__(4)`、`"a".__hash__()`，等同于对应的运算符 / 内建函数，这样带约束的泛型里 `x.__hash__()` 对每个满足约束的类型都成立。
- **容器里的 struct**：`print` / `==` / `in` 穿过 `list`、tuple、`dict` 的值与 `T | None` 到达元素时，使用元素 struct 的 `__repr__` / `__eq__`，比较元素时与 CPython 一样先看是不是同一个实例（`x is y` 成立就不调用 `__eq__`；单独写的 `a == b` 仍然直接调用 `__eq__`）；union / enum 元素同样如此，只是没有身份，总是调用 `__eq__`；这要求方法是标准签名（`__eq__(self, other: C) -> bool`、`__repr__(self) -> str`），写在哪个 `impl` 里都行。没有 `__repr__` 的 struct `print` 仍报 `cannot print`，没有 `__eq__` 的 struct 写 `==` 仍报错并提示用 `is`。
- **派生**：`struct` 上一行写 `@derive(Eq, Ord, Hash, Repr)`（任选其中几个，顺序无关），编译器按字段逐个生成对应方法，要求每个字段的类型都**实现**该 trait（struct 字段须派生或实现它），否则逐个字段报错：`Eq` 逐字段 `==`（没有字段时为 `True`）；`Ord` 与 tuple 相同的字典序，按字段声明顺序取第一个不相等的字段比 `<`；`Hash` 用 FNV 式的乘法混合组合各字段哈希（确定性，但不承诺跨版本稳定）；`Repr` 输出 dataclass 风格的 `Point(x=1, y=2)`，`str` 字段像在容器里一样带引号，泛型 struct 实例用模板名（`Box(item=1)`）；派生的 `Repr` 不检测循环，经由字段指回自身的对象（`a.next = a`）打印时会一直递归到栈溢出，不像 Python 的 dataclass 那样输出 `...`。派生出的方法是普通方法，也可以直接调用（`p.__eq__(q)`）。`union` 同样可以派生这四个 trait（RFC-0008 §4.6、RFC-0018），要求每个变体的每个载荷字段都实现它，报错时指明变体与字段：`Eq` 先比变体再逐字段比；`Ord` 先按变体的声明顺序，同一变体再按字段的字典序；`Hash` 混合变体序号与各字段的哈希；`Repr` 输出构造语法 `Color.Red`、`Token.Int(42)`、`Shape.Circle(r=1.0)`（用裸 union 名）。纯 `enum` 自动内置实现 `Eq`、`Hash`、`Repr`（重复 `@derive` 或手写覆盖均报错），仅 `Ord` 需按需选择加入：`@derive(Ord)` 按声明序数比较，按底层值排序须手写 `impl Ord for E`。只有这四个 trait 可以派生（`@derive(Add)` 报错并提示写 `impl Add for S`），同一个 trait 不能写两次；派生与手写互斥：`@derive(Eq)` 与 `impl Eq for S`、或固有 `impl` 里的 `__eq__` 同时出现都报错。不派生也不实现就没有默认实现——这正是 M2 拒绝给 `print(obj)` / `obj == obj` 一个隐式默认值的原因，现在改为显式选择加入。
- **内建类型的实现**（约束检查用）：`int` 实现 `Eq`、`Ord`、`Hash`、`Repr`、`Add`、`Sub`、`Mul`、`FloorDiv`、`Mod`、`Neg`（不实现 `Div`：`int / int` 是 `float`，不是 `Self`）；`float` 实现 `Eq`、`Ord`、`Repr` 与全部六个算术 trait，不实现 `Hash`（NaN 无法满足哈希一致性）；`bool` 实现 `Eq`、`Ord`（`False < True`）、`Hash`、`Repr`；`str` 实现 `Eq`、`Ord`、`Hash`、`Repr`、`Add`；`tuple` 在所有元素都满足时实现 `Eq`、`Ord`（字典序）、`Repr`，只有由 `int`、`bool`、`str` 组成的扁平 tuple 实现 `Hash`；`list` 在元素满足时实现 `Eq`、`Repr`（可变，不实现 `Hash`），并实现 `Add`（拼接）；`dict` / `set` 在元素满足时实现 `Repr`（它们还没有 `==`，见 3.10）；`T | None` 在 `T` 满足时实现 `Eq`、`Repr`；`Result<T, E>` 在 `T`、`E` 都满足时实现 `Eq`（先比标签，再比活跃的载荷）、`Repr`（`Ok(...)` / `Err(...)`，载荷按容器内的形式），`None` 载荷视为两者都满足，不实现 `Ord`、`Hash`（RFC-0004）。`Hash` 恰好是 dict 的 key 与 set 的元素所需要的，所以它跟着 3.10 的 key 规则走：`T | None`、`Result<T, E>` 与含 struct / `union` / `enum` 成员的 tuple 暂不实现 `Hash`（`hash(x)`、`T: Hash` 约束与派生的 `Hash` 都拒绝它们），等它们能作 key 时再一起放开。用户 trait 只能由写了 `impl Trait for S` 的 struct、union 或 enum 实现。
- `is` 仍然比较身份，与 `Eq` 无关。
- 新增内建函数 `repr(x)`（`x` 在容器里会被打印成的文本，作为 `str`）与 `hash(x)`（`int`；接受的正是能作 key 的类型，见上；`int` 的哈希是它自己，`str` 与 dict 的 key 用同一个哈希函数）。

**struct / `union` / `enum` 作为 key**（`dict` 的 key、`set` 的元素，RFC-0008 §4.6 #3）：必须**实现** `Hash`（于是也实现了 `Eq`），派生的、纯 `enum` 内建的与手写的都行；泛型 struct / `union` 实例在字段满足时可以，检查型泛型里带 `T: Hash` 约束的 `T` 也可以（如 `struct Counter<T: Hash> { counts: dict<T, int> }`）。所有 dict / set 操作——`d[k]`、`d[k] = v`、`in`、`get`、`pop`、`add` / `remove` / `discard`、字面量与推导式——都可用，迭代、`keys()` / `values()` / `items()`、`sorted(d)` 与打印照常（打印用 key 的 `__repr__`）。
- **三档键形与不回调**：运行时从不调用用户代码（wasm 上运行时是另一个模块，没有共享函数表）。第 1 档派生 `Eq`+`Hash` 的 `union` 与纯 `enum` 走 `KEY_I32 = 6`（4 字节无指针标签，运行时直接按 `u32` 哈希比较、零用户回调；缺键由生成代码调用 `ty_dict_key_missing`）。struct 与第 3 档堆 `union` 走 `KEY_CLASS = 5`（单指针探测），第 2 档内联 `union` 与手写 `Eq`/`Hash` 的第 1 档走 `KEY_VALUE = 7`（按目标位宽打包 `size`/`align`/`has_pointers` 进描述符，保 GC 扫描正确）。探测路径由生成代码先调用 `__hash__`，再调用 sema 合成的**探测函数**（用 `ty_dict_probe` 枚举候选槽：`KEY_CLASS` 经 `ty_dict_probe_key` 以 `stored is key or stored.__eq__(key)` 确认，`KEY_VALUE` 经 `ty_dict_probe_key_ptr` 按值读出直接调用 `stored.__eq__(key)` 无 `is` 短路），最后用 `ty_dict_probe_slot` / `_insert` / `_remove` 取槽（缺键调用 `__repr__` 或 `<Name object>` 后 `ty_dict_key_missing` panic）。wasm 上 `KEY_VALUE` 的 `__hash__` 与探测全程在局部变量里完成、绝不触碰静态键缓冲 `ty_key_buf()`，仅在插入未命中且全部回调结束后立刻写入并调用 `ty_dict_probe_insert`（查找/删除从不触碰）。`int` / `bool` / `str` / tuple key 的快速路径与生成代码完全不变。
- **哈希的混合**：运行时把 `__hash__` 的结果像 `int` key 一样再混合一次（`hash_int`）再取槽位，所以 `return self.x` 这样的弱哈希也分布均匀，只有 64 位哈希相等的条目才会调用 `__eq__`。
- **哈希一致性**：`a == b` 必须蕴含 `hash(a) == hash(b)`。派生的 `Hash` 与派生的 `Eq` 逐字段对应——每个字段的哈希都与该字段的 `==` 一致（`int` 是自身、`str` 按内容、struct 字段用它自己实现的 `Hash` / `Eq`）——所以两者都派生时自动一致；手写 `__hash__` 或 `__eq__` 时由程序员保证。违反这条规则、把 key 放进表之后修改它的字段、或在 `__eq__` 里修改正在查找的表，结果都可能找不到已有的 key 或插入重复的 key，但不会破坏内存安全：运行时在使用前重新校验生成代码交回的每个位置。

**`sorted` 作用于 `Ord` 类型**：运行时只排序标量及其扁平 tuple；其他实现 `Ord` 的元素类型（struct、含 struct 的 tuple、带 `T: Ord` 约束的 `T` 的实例）由 sema 按元素类型单态化出一份自底向上的归并排序（HIR，两个缓冲区交替），只调用 `__lt__`：右段元素严格小于左段元素时才先取右段，因此是稳定排序，与 Python 一样只依赖 `<`。

**容器的文本**：f-string 的 `{x}` 与 `str(x)` 接受容器（及其 `T | None`），文本就是 `repr(x)`，即 `print` 写出的内容；因此 `T: Repr` 的检查型泛型里写 `f"{x}"`，用容器类型实例化同样成立。渲染容器时调用的元素 `__repr__` 是用户代码：它自己的 `print` 照常写到标准输出，不会混进容器的文本（`repr(xs)`、f-string 与 `str(xs)` 返回的恰好是容器的文本）；`print(xs)` 先渲染出整段文本再写出，所以这些输出出现在容器之前，与 Python 一致。`__repr__` 里再对容器调用 `repr` 也照常嵌套。

**实现要点**：派生方法与少量辅助函数（tuple 的 `<` 与哈希、struct / `union` 上的 `min` / `max`、探测键的探测函数、`Ord` 类型的归并排序）由 sema 直接写成 HIR，对 codegen 而言只是普通函数。codegen 多认识的事：`hir::Program::protocols` 里登记的 `__eq__` / `__repr__` 与探测键（struct、第 3 档 `union`、第 2 档及手写第 1 档 `union`）的 `__hash__` / 探测函数、探测函数里的 `TableProbe` / `TableKey`（`KEY_CLASS` 调 `ty_dict_probe_key`，`KEY_VALUE` 调 `ty_dict_probe_key_ptr` 并按值加载）、`repr(x)`（`ty_repr_begin`/`_end`/`_suspend`/`_resume`）、`str` 与 `bool` 的哈希（`ty_str_hash`），以及 `bool` 的无符号大小比较。sema 在收集声明之前把每个 `struct` / `union` / `enum` 与指向它的全部 `impl` 块合并；LLVM IR 的 `%C.<n>`、TBAA 的 `class.field` 与运行时的 `KEY_CLASS` 是内部名字，未随之改名。定义处检查的不透明类型参数是 sema 内部的伪 struct，检查结束后连同其实例整体回滚；探测函数与缺键 `__repr__` 在函数体及入口点实例化完成后，按类型表里出现过的 `dict<K, V>` / `set<K>` 统一登记（`KEY_I32` 仅登记 `__repr__`）。

---

## 4. 类型系统

### 4.1 内建类型

| 类型 | 表示 | 说明 |
|---|---|---|
| `int` | i64 | 默认整数类型，溢出回绕 |
| `float` | f64 | 默认浮点类型 |
| `bool` | i1（存储为 i8） | `True` / `False`，无 truthiness |
| `str` | 不可变 UTF-8 引用 | 堆上不可变原子块 `{byte_len: i64, char_len: i64, bytes}`，不交由 GC 扫描 |
| `bytes` | 可变字节缓冲引用 | 受追踪头部 `{len: i64, cap: i64, data: ptr}` 指向原子字节块（RFC-0009 §4.10）；`bytes \| None` 走空指针 niche；实现 `Eq`、`Repr`、`Add`（不实现 `Hash` / `Ord`） |
| `i8` `i16` `i32` `i64` | 定宽有符号整数 | 显式使用，无隐式提升 |
| `u8` `u16` `u32` `u64` | 定宽无符号整数 | 同上 |
| `f32` `f64` | 定宽浮点 | `float` 即 `f64` 的别名 |
| `list<T>` | 动态数组 | 引用类型，连续存储 |
| `dict<K, V>` | 哈希表 | 引用类型，插入有序的紧凑哈希表（runtime 的 `dict.rs`，见 3.10） |
| `set<T>` | 哈希集合 | 引用类型，同一张表，value 为零字节 |
| `tuple<A, B, ...>` | 定长异构元组 | **值类型**，按字段展开 |
| `Result<T, E>` | `{ i8, T, E }` | **值类型**（RFC-0004）：标签 0 为 `Ok`、1 为 `Err`，两个载荷不重叠，`None` 载荷不占位，非活跃一侧填零；wasm 上展开为标签加两侧载荷 |
| `union` / `enum`（RFC-0008、RFC-0018） | 按变体分三档 | **值类型**。第 1 档：纯 `enum` 或只有单元变体的 `union`，值就是 `i32` 标签。第 2 档：不递归，且载荷的叶子按类别（`i8`、`i32`、指针、`i64`、`f64`）各取所需最多的变体的槽数、连同标签合计不超过 32 字节时，内联为 `{ i32 标签, 槽位... }`，各变体的载荷叠在同类槽上，非活跃槽填零；wasm 上展开为标签加各槽位。第 3 档（递归或更大）：指向按本变体大小分配的堆对象 `{ i32 标签, 字段... }` 的指针，单元变体是只读的共享单例（原生是常量，wasm 由 `_start` 与字符串字面量一并写入）。`U \| None` 在第 3 档走空指针 niche，其余两档在值旁边加标签 |
| `std.io.IoError` | 不透明引用 | 指向运行时记录 `{ kind, message }` 的 GC 指针（RFC-0006、RFC-0013、RFC-0017）；无字段、无构造器、只实现 `Repr` 并提供 `message() -> str`、`would_block() -> bool` 与 `not_found() -> bool`；`IoError \| None` 走空指针 niche |
| `std.net.{TcpListener, TcpStream, Poller, PollEvent}` | 不透明引用 | 仅原生目标（RFC-0013）；非阻塞 TCP 句柄与 `poll(2)` 事件循环类型，无字段、无构造器、不实现任何 trait，`T \| None` 走空指针 niche，需显式 `close()` |
| `c_ptr` | 不透明非空指针 | C `void *`（原生 8 字节 `ptr`、wasm 4 字节 `i32`，RFC-0007）；仅由 `extern` 函数产出与消费，无运算符与 trait，`c_ptr \| None` 走空指针 niche，GC 不扫描 |
| `None` | unit | 唯一值 `None`，零大小 |

此外，`c_int` 与 `c_str` 是仅供 `extern` 签名使用的边界类型名（RFC-0007 §4.3）：调用方仍传递与接收普通的 `int` 与 `str`，不能将它们用作局部变量、字段或普通函数的类型。

### 4.2 值语义与引用语义

| 分类 | 类型 | 赋值/传参行为 |
|---|---|---|
| 值 | `int` `float` `bool`、定宽数值、`tuple`、`Result<T, E>`、`union`、`enum` | 复制 |
| 不可变引用 | `str`、`std.io.IoError` | 共享指针，内容不可变，语义上等价于值 |
| 可变引用 | `struct` 实例、`list` `bytes` `dict` `set` | 共享指针，一处修改处处可见 |

这条划分和 Python 直觉一致（改 list 会影响调用方，改 int 不会），但**原因不同**：Python 是「一切皆对象 + 不可变性」，typhoon 是「小的定长数据按值，堆上容器按引用」。

`bool` 在寄存器与局部变量槽中是 `i1`，在 struct 字段、list 元素与 tuple 成员中存储为 `i8`（存入 `zext`、取出 `trunc`）；这样容器元素有确定的字节大小，同时布尔运算仍在一位上完成。`tuple` 作为 LLVM 的一等聚合值（first-class aggregate）按值传参与返回，成员用 `insertvalue` / `extractvalue` 访问，不经过内存；`Result<T, E>` 同样如此。`Result<T, E>` 只有在两个载荷都不含指针时才不含指针，所以 `list<Result<int, int>>` 走 `ty_alloc_atomic`，`list<Result<int, str>>` 交给 GC 扫描。`union`（RFC-0008、RFC-0018）没有字段赋值，所以第 3 档共享同一个堆对象也是值语义；第 1 档与没有指针槽的第 2 档不含指针，第 3 档对象只在有含指针的字段时交给 GC 扫描。

### 4.3 数值语义

- **整数溢出回绕**（Go 语义），不 panic。理由：内层循环里不插入溢出检查分支，是第 2 节性能目标的前提之一。*开放*：debug 模式下是否改为 trap（见第 9 节）。
- **无隐式数值转换**，包括 `int` → `float`。必须写 `float(x)` / `int(x)` / `i32(x)`。`int(f)` 向零截断。在 C FFI 边界上，`c_int` 实参同样不静默截断：调用前做 32 位有符号整数范围检查，越界则 panic（RFC-0007 §4.3 #5），使本条规则在边界处同样成立。
- 混合宽度运算非法：`a: i32 + b: i64` 报错，需要显式转换。
- `/` 在两个整数上返回 `float`；`//` 与 `%` 采用 Python 的向下取整（floor）语义，商向负无穷取整、余数符号跟随除数。
- **除零 panic**（整数除零、`%` 零）；浮点除零遵循 IEEE 754，得到 `inf` / `nan`，不 panic。
- **索引越界 panic**，`dict` 取不存在的 key panic。panic 先刷新 stdout，再向 stderr 打印 `panic: <msg>`（不带位置）并以退出码 101 退出。panic **永远不可捕获**，它表示程序自身的 bug；可预期的失败用 `Result<T, E>` 表达（RFC-0004）。用户代码可以用语句 `panic(msg)` 主动 panic。
- **list / bytes / str 的负索引采用 Python 语义**：`xs[-1]` 是最后一个元素，`xs[-len(xs)]` 是第一个；调整后仍越界则 panic（`list index out of range` / `bytes index out of range`）。边界检查内联为一次无符号比较（负索引同时被它挡下），负索引的 `+ len` 修正放在冷路径上，因此不使用负索引的循环不为该特性付出代价。向 `bytes` 写入字节（`b[i] = v`、`b.append(v)`）检查 `0 <= v < 256`（一次无符号比较），越界 panic（`byte must be in range(0, 256)`，RFC-0009 §4.1 #2）。
- **`len(str)` 按 Unicode 码点计数**（Python 语义），长度缓存在字符串头部 `{byte_len, char_len}` 中，因此是 O(1)，不需要扫描 UTF-8。
- **`len` 的实参总是恰好求值一次**：tuple 的长度是其类型的一部分，`len(t)` 在编译期折叠成常数，但实参里的函数调用、输入读取与 `?` 照常执行一次（RFC-0006 §4.13 #1 的 Update）。
- **`for c in s` 产出长度为 1 的 `str`**（一个码点一个值）；ASCII 走运行时的 128 项静态字符串表，整个扫描不分配。
- **字符串运行时构造与切片键快路径**（M4）：
  - **统一构造入口**：运行时所有需要校验 UTF-8 的字符串构造（连续字节、`std.io`/`std.fs` 分块暂存、`std.env`/C FFI 有损解码）统一通过接受分块字节视图的内部构造入口完成——一趟校验 UTF-8 并计数码点，再单次原子分配（`ty_alloc_atomic`）并直接写入字节；`+` 拼接与 `str.join` 同样在预计算字节数和码点数后直写目标块，不分配中间 `Vec` 或 `String`。
  - **切片作为 `dict<str, V>` / `set<str>` 键的无分配快路径**：原生后端对直接写法（如 `d.get(s[a:b], default)`、`d[s[a:b]] = v`、`s[a:b] in d`）以及仅作 `str` 表键使用的单次赋值局部变量（`let k = s[a:b]`）跳过切片分配，改为传递 `(base_str, start, stop)` 给切片键探测入口；对纯 ASCII 基串，多字节切片按借用字节直接哈希与探测（命中时不分配，仅插入新键时物化）、单字节切片复用静态 ASCII 串指针；非 ASCII 基串退回标准切片物化路径并缓存键指针。`TyDict` 内嵌单槽查找缓存并以标签区分普通键与切片键（切片缓存将基串与已物化键指针保存于受追踪的 `TyDict` 头部以确保 GC 可达），使 `counts[k] = counts.get(k, 0) + 1` 每轮仅切片、哈希并探测一次。wasm 后端沿用标准物化路径，两边输出逐字节一致。
- **浮点运算不做 FMA 融合**：`fadd` / `fsub` / `fmul` / `fdiv` 均为标准 IEEE 754 逐操作舍入，不开 `contract` 或任何快速数学标志，从而保证原生后端与 WebAssembly 后端在所有平台上产生除 NaN 的符号与载荷外逐位一致的浮点结果（打印输出逐字节一致，见 RFC-0006 §4.11；NaN 位规范化见 RFC-0009 §4.7）。
- **幂运算的降低**：当指数写作浮点字面量或具名常量（含其一元 `+` / `-`）且值为 `0.5` 时，编译期常量折叠与两后端运行期统一按 IEEE 754 `sqrt(x)` 求值（因此 `(-0.0) ** 0.5` 为 `-0.0`、`(-inf) ** 0.5` 为 `nan`，与 `pow` 不同）；指数写作字面量或具名常量且值为 `2.0`（或整数幂 `x ** 2`）时统一按 `x * x` 求值；其余浮点幂（包括 `(1.0 / 2.0)` 这类复合常量表达式）在原生后端、wasm 后端与编译期常量折叠中统一调用运行时的纯 Rust `libm::pow`（`ty_float_pow`），避免因宿主 C 数学库实现不同而分叉。整数幂由运行时的 `ty_int_pow` 按平方求幂计算，同样回绕；**负指数 panic**（`int ** int` 的结果必须是 `int`，需要负指数请写 `float(x) ** float(y)`）。

### 4.4 类型推断

- **函数签名必须完整标注**（参数与返回值），签名不参与推断。这保证了类型检查是模块内局部的，也保证错误信息指向声明处而不是遥远的调用点。
- **函数体内做双向局部类型推断**（bidirectional type checking）：自顶向下传播期望类型（checking 模式）、自底向上综合类型（synthesis 模式）。
- **不做全程序 Hindley–Milner**：没有全局约束求解、没有类型变量泛化。代价是空容器字面量需要标注（`xs: list<int> = []`），收益是推断结果可预测、错误信息定位准确、编译速度线性。
- 泛型函数调用点通过实参类型做**一阶匹配**推断类型实参，失败则要求显式实例化。

### 4.5 泛型的实现：单态化

每个 `(泛型函数/结构体/union, 类型实参元组)` 组合生成一份特化代码，符号名做 name mangling：函数是 `ty_user_<名字>`，方法与关联函数是 `ty_method_<struct/union/enum 名>.<名字>`（`.` 不会出现在标识符里，所以方法与函数、`A.b__c` 与 `A__b.c` 互不冲突），类型实参里的 `<` `>` `,` `|` 转义成 `.L` `.G` `.C` `.U`，sema 自己写的辅助函数是 `ty_builtin_…`。入口模块的条目保持这些裸名字；非入口模块 `a.b` 的条目在符号里凡是出现条目名的地方都写作 `a$b$Name`（RFC-0005）：`ty_user_geo$area`、`ty_method_geo$shapes$Circle.area`、类型实参里的 `ty_user_first.Lgeo$Point.G`。`$` 可以出现在不加引号的 LLVM 标识符里，却不会出现在 Typhoon 标识符里，所以限定的符号之间、与裸符号之间都不会冲突，单文件程序的输出也不变。泛型 `union`（RFC-0008、RFC-0018）按同样的记忆化与深度/实例数上限单态化，支持变体构造双向推断、显式类型实参（含无括号单元变体 `Opt<int>.Empty`）、`impl<T>` 与 `@derive(Eq, Ord, Hash, Repr)`；其三档布局在收集结束与函数体检查期按批经 Tarjan SCC 冻结后再计算依赖它的 `StructInfo.has_pointers`，使档位与 GC 扫描判定不受声明顺序影响。`extern` 块里的函数不改名，原样使用其 C 符号名；`main`、`GC_*`、`__*` 与 `_[A-Z]*` 在所有模块禁止声明，`ty_*` 仅保留给 `std` 模块（RFC-0007 §4.6 #3–#4）。好处是零抽象开销、可完全内联、数值代码可向量化；代价是编译时间与二进制体积随实例化数量增长（后续可加实例化缓存与代码去重）。

### 4.6 内建函数与输出格式

MVP 提供的内建：`print`、`len`、`range`、`float` / `int` / 定宽转换、`sorted`、`abs`、`min`、`max`、`str`；M3 加入 `repr` 与 `hash`（见 3.11）。RFC-0009 加入 `bytes()`、`ord(s: str) -> int`、`chr(n: int) -> str` 与 `float.from_bits(n: int) -> float`（及 `x.to_bits() -> int`，所有 NaN 规范化为 `0x7FF8000000000000`）。RFC-0010 在 `print` 旁加入 `eprint(...)`（格式化规则与 `print` 相同，无缓冲单次写入标准错误；写标准错误前先刷新待写标准输出）。RFC-0004 加入：

- `panic(msg: str)`：只能作语句，发散（之后不需要 `return`）；同名的用户函数会遮蔽它。
- `int.parse(s) -> Result<int, str>`：严格匹配 `sign? digit+`（不去空白，不接受 `_` 与进制前缀，允许前导零），先查语法再查范围；错误为 `"empty string"`、`"invalid digit"`、`"out of range"`，解析从不回绕。
- `float.parse(s) -> Result<float, str>`：十进制字面量（`1.`、`.5`、`1e3` 等）或不分大小写的 `inf` / `infinity` / `nan`，都可带符号；正确舍入，超出范围得到带符号的 `inf` / `0.0` 而不是错误；错误为 `"empty string"`、`"invalid float literal"`。作用域里有名为 `int` / `float` 的局部时，`int.parse(...)` 是该局部上的方法调用。

两者由运行时的 `ty_int_parse` / `ty_float_parse` 实现，结果写进调用方提供的格子（原生是入口块的 `alloca`，wasm 是 `_start` 只在程序用到 `.parse` 时才分配的 8 字节格子），错误是运行时的静态字符串，整个过程不分配。

容器方法（MVP）：`list` 有 `append` / `pop` / `insert` / `clear`；`str` 有 `upper` / `lower` / `split(sep)` / `join(parts)` / `strip` / `startswith` / `endswith` / `find` / `replace` / `encode() -> bytes` / `byte_len() -> int`（`str` 不可变，返回新串或新 `bytes`）；`bytes` 有 `append(v)` / `extend(x)` / `clear()` / `find(x)` / `startswith(x)` / `endswith(x)` / `decode() -> Result<str, str>` / `decode_lossy() -> str`（其中 `extend` / `find` / `startswith` / `endswith` 接受 `bytes` 或 `str`，RFC-0009 §4.4–§4.5）；`dict` 有 `keys` / `values` / `items` / `get` / `pop`；`set` 有 `add` / `remove` / `discard`。`Result<T, E>` 有 `is_ok` / `is_err` / `unwrap` / `expect(msg)` / `unwrap_or(default)` / `unwrap_err`（RFC-0004，只接受位置实参）。

标准库虚拟模块（RFC-0006、RFC-0009、RFC-0010、RFC-0013，调用只接受位置实参）：

- `std.env`：`args() -> list<str>`（不含程序名；每次返回新列表；非法 UTF-8 字节按 U+FFFD 替换）；`get(name: str) -> str | None`（按字节匹配变量名，空名或含 `=` / NUL 返回 `None`，非 UTF-8 值按 U+FFFD 替换，RFC-0010 §4.6）；`current_exe() -> Result<str, IoError>`（**仅原生目标**，wasm 后端与 playground 编译期拒绝；Linux 读 `/proc/self/exe`，macOS 调 `_NSGetExecutablePath` + `realpath`（`realpath` 失败时回退原始路径），返回 UTF-8 路径，RFC-0017 §4.8 #6）。
- `std.io`：`read_stdin() -> Result<str, IoError>`、`read_stdin_bytes() -> Result<bytes, IoError>`（RFC-0010 §4.10）、`read_line() -> Result<str | None, IoError>`（三者共用一个 64 KiB 缓冲，每次向宿主 refill 前若 stdout 有待写内容则先刷新；`read_line` 去掉 `\n` 与其前至多一个 `\r`；非法 UTF-8 报 `Err` 并消费对应字节；读失败报 `other error` 并视为输入结束，但非阻塞模式的标准输入暂无数据（`EAGAIN`）不算失败，原生用 `poll`、Node 重试 `fs.readSync`，等到有输入）；`write(data: bytes | str)`、`write_err(data: bytes | str)`、`flush()`（原样写字节不加换行；写 stderr 与每次 `std.fs` 调用前均先刷新待写 stdout，RFC-0010 §4.2）；不透明错误类型 `IoError`（`message() -> str`，格式 `<verb> <subject>: <reason>`，动词覆盖 `read` / `write` / `list`、`std.net` 专用的 `listen` / `accept` / `connect` / `shutdown` / `poll` / `addr`，以及 `std.process` / 原生驱动原语的 `run` / `create_dir` / `remove` / `remove_dir` / `make_temp_dir` / `canonicalize` / `current_exe`，固定英文原因表，实现 `Repr`，渲染为 `IoError("<message>")`，RFC-0010 §4.11、RFC-0017 §4.7；以及双后端可用的内联谓词 `would_block() -> bool`（RFC-0013 §4.1、§4.9 #1）与 `not_found() -> bool`（检查 `kind == 1`，零运行时导出，RFC-0017 §4.7 #4））。
- `std.fs`：`read_text(path: str) -> Result<str, IoError>`、`read_bytes(path: str) -> Result<bytes, IoError>`（RFC-0009 §4.9）、`write_text(path: str, text: str) -> Result<None, IoError>`、`write_bytes(path: str, data: bytes) -> Result<None, IoError>`（创建或截断文件，不创建父目录，逐检查 open / write / close，RFC-0010 §4.8）、`list_dir(path: str) -> Result<list<str>, IoError>`（不含 `.` / `..`，按 UTF-8 字节/码点升序排序，含非 UTF-8 文件名时整体报 `invalid UTF-8`，RFC-0010 §4.9）、`exists(path: str) -> bool`、`is_file(path: str) -> bool`、`is_dir(path: str) -> bool`（跟随符号链接，任何错误返回 `False`）。另含 5 项**仅原生目标**驱动原语（wasm 后端与 playground 编译期拒绝，不向 `typhoon_rt.wasm` 增加任何代码，RFC-0017 §4.8）：`create_dir_all(path: str) -> Result<None, IoError>`（自顶向下回退 `mkdir` + `stat(S_ISDIR)` 幂等判重）、`remove_file(path: str) -> Result<None, IoError>`（`unlink`，不跟随符号链接，Linux/macOS 对目录统一报 `is a directory`）、`remove_dir_all(path: str) -> Result<None, IoError>`（先剥离尾部 `/` 并拒绝根与 `.`/`..`，经父目录描述符 `fstatat(AT_SYMLINK_NOFOLLOW)` + `openat(O_NOFOLLOW | O_DIRECTORY)` + 堆栈 `unlinkat` 与 `ENOTEMPTY` `rewinddir` 重试，绝不跟随顶层或子级符号链接）、`make_temp_dir(prefix: str) -> Result<str, IoError>`（拒绝含 `/` / `\0` / `..` 的前缀，先校验 `$TMPDIR` UTF-8 再以 `mkdtemp` 原子创建 `0700` 目录）、`canonicalize(path: str) -> Result<str, IoError>`（`realpath` 规范化并校验 UTF-8）。空路径与含 NUL 的路径在所有接受路径参数的 `std.fs` 函数中不问宿主直接判不存在（RFC-0010 §4.8 #4；`make_temp_dir` 接受前缀参数，允许空前缀并对含 `/` / `\0` / `..` 的前缀报 `other error`）。
- `std.net`（**仅原生目标**，wasm 后端与 playground 编译期拒绝，RFC-0013）：`listen(addr: str) -> Result<TcpListener, IoError>`、`connect(addr: str, timeout_ms: int) -> Result<TcpStream, IoError>`（仅字面 `ip:port` / `[ipv6]:port`，不做 DNS）、`poller() -> Result<Poller, IoError>`；不透明句柄 `TcpListener`（`accept` / `local_addr` / `close`）、`TcpStream`（`read_into(buf, max)` / `write(data)` / `write_from(data, start)` / `shutdown_write` / `peer_addr` / `close`）、`Poller`（`register_listener` / `register` / `modify` / `unregister` / `wait(timeout_ms)` / `close`，底层用水平触发 POSIX `poll(2)` 并接入 `std.signal` self-pipe 唤醒与排空）与 `PollEvent`（`token` / `is_readable` / `is_writable`）。全部 socket 均非阻塞且 `FD_CLOEXEC`，显式幂等 `close()` 自动从所有 `Poller` 脱钩，无 GC finalizer；`IoError` 仅对 `std.net` 追加 kind `7..=13`。
- `std.time`：`time() -> float`、`time_ns() -> int`（墙钟，自 1970 UTC 纳秒）、`monotonic() -> float`、`monotonic_ns() -> int`（单调钟，RFC-0010 §4.7）。
- `std.process`：`exit(code: int)`（双后端可用，只能作语句，发散；要求 `0 <= code <= 255`，越界 panic；退出前刷新待写 stdout，RFC-0010 §4.3）；同步子进程执行（**仅原生目标**，wasm 后端与 playground 编译期拒绝，RFC-0017）：`command(program: str) -> Command` 与不透明类型 `Command`（`arg(bytes | str)` / `args(list<str>)` / `stdin(bytes | str)` / `env(str, str)` / `env_clear()` 原地修改并返回 `Command`；`output() -> Result<Output, IoError>` 与 `status() -> Result<ExitStatus, IoError>`）、`Output`（`status()` / `stdout()` / `stderr()`，后两者返回副本 `bytes`）与 `ExitStatus`（`code() -> int | None` / `signal() -> int | None` / `success() -> bool` / `exit_code() -> int`，信号终止映射为 `128 + sig` 且夹紧在 `0..=255`）。底层基于 `posix_spawnp` + 运行时内部 `poll(2)` + `waitpid`，恢复子进程 `SIGPIPE = SIG_DFL` 并清空信号掩码，管道双端 `FD_CLOEXEC` 且仅父端 `O_NONBLOCK`，`spawn` 前刷新 stdout，`status()` 期间守护 `SIGINT`，全部错误路径 `SIGKILL` + `waitpid` 回收防僵尸，不向 `typhoon_rt.wasm` 增加任何代码。
- `std.signal`（**仅原生目标**，wasm 后端与 playground 编译期拒绝，RFC-0010 §4.5）：`catch_shutdown()`、`shutdown_requested() -> bool`（首次收到 `SIGTERM` 或 `SIGINT` 置位并写入内部管道，第二次收到按信号终止进程，含容器 PID 1 回落 `_exit(128 + n)`）。

标准库源码模块（`crates/std-sources/std/`，按 RFC-0012 随编译器内嵌并按需加载，零 `extern`、零运行时 ABI 变更，RFC-0014）：

- `std.json`（双后端与 playground 可用，`Targets::Both`）：RFC 8259 流式只写 JSON 编码器，提供 `quote(s: str) -> str` 与 `JsonWriter`（`new` / `begin_object` / `end_object` / `begin_array` / `end_array` / `key` / `null` / `bool` / `int` / `str` / `float` / `field_*` / `to_bytes` / `to_str` / `clear`）；`float()` 与 `field_float()` 先校验状态再判有限性，遇 `NaN`/`±inf` 返回 `Err("json: non-finite float")` 且不改动写入器状态（方案 F1）。
- `std.http.proto`（双后端与 playground 可用，`Targets::Both`）：可移植 HTTP/1.1 协议与静态路径工具，提供 `MAX_HEADER_BYTES`、`DEFAULT_MAX_BODY_BYTES`、`MAX_HEADER_FIELDS`、`Request`（含 `header(name)`）、`Response`（`empty` / `text` / `json` / `bytes` / `with_header`）、`@derive(Eq, Repr) ParseError`、`ParsedRequest`、`parse_request`、`format_response_head`、`format_response`、`format_http_date`（RFC 9110 IMF-fixdate）、`resolve_static_path`、`mime_type`、`reason_phrase`。
- `std.http`（**仅原生目标**，`Targets::NativeOnly`，wasm 后端与 playground 编译期拒绝）：基于 `std.net` 的单线程非阻塞 HTTP/1.1 服务端，提供 `Handler` trait、`ServerConfig`（全字段默认值与 `default()`）、单态化 `serve<H: Handler>` / `serve_with` / `serve_listener` 与无状态 `serve_static`；内置 10 s 全请求超时（`408`）、30 s 空闲超时、`EMFILE` 退避、错误/关闭排空、`> 4 KiB` 响应体零拷贝写出（带 `body_len` 守卫）、`SIGTERM`/`SIGINT` 优雅退出与 stderr 访问日志。

`print` 的输出格式（golden test 依赖它，必须稳定）：

| 类型 | 输出 |
|---|---|
| `int` | 十进制，负号前置 |
| `float` | 最短往返表示，且**始终带小数点**：`5.0`、`3.5`、`1e+30` |
| `bool` | `True` / `False` |
| `str` | 原文，不加引号 |
| `bytes` | 纯可打印 ASCII 字面量 `b"..."`（`\\` `\"` `\n` `\r` `\t`，其余非 `0x20..=0x7E` 字节写作小写 `\xNN`，顶层与容器内一致，RFC-0009 §4.8 #2） |
| `None` | `None` |
| 容器 | 类 Python 的 repr：`[1, 2]`、`{"a": 1}`、`{1, 2}`（空 set 为 `set()`）、`(1, "a")`，`str` 元素带引号；dict / set 按插入顺序输出 |
| `Result` | `Ok(<载荷>)` / `Err(<载荷>)`，载荷按容器内的形式输出（`str` 带引号，`None` 载荷写作 `None`） |
| `std.io.IoError` | `IoError("<message>")`，顶层与容器内格式一致，`<message>` 按容器内 `str` 转义 |
| struct 实例 | `__repr__` 的结果（`@derive(Repr)` 生成 dataclass 风格的 `Point(x=1, y=2)`，见 3.11）；没有 `__repr__` 时 `print` 报 `cannot print` |
| `union` / `enum` 值 | `__repr__` 的结果（`union` `@derive(Repr)` 与纯 `enum` 内置 `Repr` 均生成构造语法 `Color.Red`、`Status.Success`、`Token.Name("x")`、`Shape.Circle(r=1.0)`，RFC-0008、RFC-0018；带底层值的纯 `enum` 仍打 `Enum.Member`，底层值用 `.value` 读取）；没有 `__repr__` 的 `union` `print` 报 `cannot print` |

`print` 接受多个实参时以单个空格分隔，末尾换行。

---

## 5. 内存管理

### 5.1 MVP：Boehm GC

- 使用 **Boehm-Demers-Weiser GC（bdwgc）**，与 runtime 及程序经 `@link` 链接的 C 代码一起**静态链接**进产物，并由驱动在每次原生构建后校验动态依赖白名单（RFC-0007 §4.5 #2），保持「单二进制」承诺。
- 所有堆对象经由 runtime 的 `ty_alloc(size, kind)` 分配；编译器不直接调用 `malloc`，也不生成裸指针算术之外的内存操作。
- **传给 C 的 GC 内存规则（RFC-0007 §4.7 #3、§4.17 #2）**：`c_str` 实参由运行时拷贝到带 NUL 结尾的临时缓冲区，调用方保证它在本次调用及其 `c_str` 返回值拷贝完成之前保持可达；C 函数不得在返回后保留该指针，也不得对其调用 `free` 或修改其内容，更不得返回指向该缓冲区的 `c_ptr`。`c_ptr` 指向的 C 侧内存由用户按 C API 契约手动管理，GC 不会释放它。Linux（`libgc-dev`）与 macOS（Homebrew `bdw-gc`）两个 CI 平台所用的静态 `libgc.a` 均未开启 `REDIRECT_MALLOC`（无 `malloc`/`calloc`/`realloc`/`free` 符号定义），且默认 `GC_all_interior_pointers = 1`（`GC_get_all_interior_pointers()` 在 `GC_INIT()` 前后均为 `1`），因此 C `malloc` 分配的内存不会被 Boehm GC 扫描，内部指针默认保持可达；§4.7 的规则在两个平台上均按此契约成立。
- 选 Boehm 的唯一理由是**它让我们跳过整个 GC 工程**，先把语言前端和 codegen 做对。它是保守式、stop-the-world 的标记清扫，性能不理想，但正确性成本极低。

#### 5.1.1 代码生成的 GC 安全约束

Boehm 保守地扫描寄存器、栈、静态数据和堆块，认指向块首和块内的指针（interior pointer 已开），但不认落在块外的派生指针。LLVM 不保证「对象还会被访问时，寄存器或栈上一定留着指向它的块内指针」。例如原生 `-O2` 下，循环强度削减会把循环里 `names[i % 7]` 的地址改写成每轮加 8 的指针，几轮之后它就越过了数据块的末尾；如果 list 头部又被证明不会被调用改写、因而不再保留，循环里的分配一旦触发回收，仍在读取的数据块就会被回收。程序随后崩溃，或者不崩但结果错。

原生代码生成因此遵守下面四条前提：

1. **变量下标的取址不跨调用**：list 和 `bytes` 的元素访问先从头部读出 `data`，再做变量下标取址（`elem_slot`、`load_byte_at`、`store_byte_at`）并读写这个元素，从读出 `data` 到用完元素地址之间没有调用。头部的其他字段按语义需要读取，比如 `append` 的快路径把调用 `ty_list_grow` 之前读到的 `len` 用作新元素的下标，grow 之后只重读 `data`。另有几处把数据块的块首指针本身作为实参直接传给 runtime：`bytes_arg_parts` 为 `str` 或 `bytes` 实参拆出 `(data, len)`，供 `bytes` 的部分方法、`std.io` 和 `std.fs` 的写入、`std.net` 的 `write_from` 使用。它们传的是块首而不是派生地址，也不做变量下标取址，不在这一条的范围内；runtime 的 Rust 代码在自己分配时要保证手里的裸指针仍然可达（例如 `ty_str_split` 的 `gc_reachable_here`）。
2. **返回 list 或 `bytes` 头部的 runtime 函数不标 `noalias`，也不标分配器属性**（`allocsize`、`allockind` 等）；runtime 以静态库链接，不和用户模块做 LTO。struct、`str` 这类单块对象的字段偏移是常量，派生指针总在块内，所以 `ty_alloc`、`ty_str_*` 等保留 `noalias`。
3. **会分配的 runtime 函数不标 `memory(...)`、`readonly` 之类的内存属性**。目前只有不分配的 `ty_float_pow` 标了 `memory(none)`。
4. **回收只发生在本线程的分配调用里**：runtime 不起线程，也不开增量或并发回收。

为什么这样能挡住所有优化 pass 造成的这类问题：由第 4 条，回收点一定是一次对外部函数的调用；由第 2、3 条，这次调用可能改写任何一个 list 或 `bytes` 头部。按 LLVM 的别名语义，调用之前读到的头部字段值（`data`、`len`）在调用之后不能无条件沿用，需要时只能从头部重读。于是没有哪个 pass 能把 `data` 或从它派生的地址提到含分配调用的循环之外、拿它代替调用之后的重读，而这正是本次故障的前提：派生地址跨过回收点走出数据块，头部却不再被用到。这条理由用的是别名语义，不是「某个 pass 不会做某事」，所以对循环强度削减、GVN 和 LICM 的提升、InstCombine 拆分 GEP 等所有中端 pass、所有优化级别都成立。代价只是头部字段不能跨调用缓存，第 2 节的 10 项基准上没有可测的差异。`tests/run/gc_derived_ptr_*.ty` 覆盖已知的触发形状：去掉第 2 条，它们在 `-O2` 下崩溃或输出错误结果；`crates/codegen/tests/gc_safety_ir.rs` 逐个检查这些声明的属性，不依赖某个架构上的优化是否真的改写。

**这条论证的边界**：别名语义约束的是读到的值，不约束机器码怎样表示根。回收点上仍然要有可扫描的头部指针、块内指针或等价的可达链留在寄存器或栈上。理论上后端可以把头部指针存成「头部 + 常量」这样的块外地址跨过调用、回来再还原，这在语义上同样合法，只是目前的目标上没有见到。所以升级 clang、LLVM 或新增目标平台时，要在下面的 GC 压力模式下跑回归用例，并检查汇编；要得到与后端无关的硬保证，需要显式的可扫描根或与 GC 协作的机制（例如 5.2 的精确 GC）。

**GC 压力模式**：这类问题平时要靠运气才暴露，所以原生 runtime 带一个默认关闭的压力模式。环境变量 `TYPHOON_GC_STRESS=<N>`（`N` 是十进制正整数，最大到 `usize` 的上限）让每第 `N` 次分配之前先做一次完整回收。写成 `<N>,poison`（后缀只能是小写的 `poison`）时，每个块都登记一个终结器：回收判定块不可达之后，终结器执行时把整个块填成 `0xDB`。压力模式在每次分配之前和返回之前都会跑完已经排队的终结器（分配和登记本身也可能触发回收），所以一次回收判定为不可达的块，在触发这次回收的分配返回之前就已经毒化，按需终结（finalize on demand）的 Boehm 也一样。保守扫描还会把回收时所有活着的栈帧里还没写过的槽当成根。这些槽里是更早的调用留下的旧值，可能正好指向一个已经丢了基址的块，这个块于是既不被毒化也不被复用，压力模式就漏检；而哪些槽没写过，取决于编译器怎么排栈帧。所以压力模式的分配入口先调用一个函数，把它的一个 16 KiB 局部数组清零，再在这段栈上调用真正做回收、分配和登记的函数；登记终结器用的输出参数也放在单独的函数里，不在发起回收的帧中。这样做是为了减少这类假根，不能杜绝：清零的只是那个数组，不含清栈函数自己保存的返回地址和寄存器；同一次压力分配里，较早的 Boehm 调用（回收、分配、登记）也会重新写这块栈，后面的回收仍可能扫到留下的值。16 KiB 是经验值，所以升级 Rust 或 clang 工具链时，要复核这几个函数的汇编，并在去掉第 2 条的情况下重跑压力模式，确认 `gc_derived_ptr_*` 仍然失败。于是经由回收器看不见的指针读到的多半是垃圾，而不是碰巧还没被复用的旧数据。这是尽力而为的检测：保守扫描误留下的块、没落在采样点上的回收、原内容恰好是 `0xDB`、毒化之后块又被复用，都可能漏检。未设或设成空串时关闭。以下情况程序以 `panic:` 和退出码 101 结束，而不是不带压力地照常运行：值不合法、回收被禁用（`GC_DONT_GC`），这两种在进入 `main` 之前；以及 runtime 检测到 Boehm 没能登记某个块的终结器。Boehm 若在建终结器表时就内存不足，会自己中止进程，这种情况的退出码不由 runtime 决定。打开时换掉的是分配入口（一个函数指针），而不是每次分配都要检查的标志，所以关闭时分配和原来一样，是一次对 Boehm 的间接调用，没有多出的判断。wasm 没有 GC，不受影响。golden 把自己环境里的这个变量传给每个原生用例（7.1），CI 用 `16,poison` 把原生 golden 再跑一遍。自举编译器（6.5）也是带着这个 runtime 的 Typhoon 程序，同样读取这个变量；golden 改用外部编译器时要不要把变量传给编译器，由 `TYPHOON_COMPILER_GC_STRESS` 决定（7.1）。

**加并发时必须重新设计。** 其他线程的分配可以在任意一条指令处触发回收，第 4 条不再成立，上面的论证随之失效，要和 GC 方案（5.2、第 9 节第 3 条）一起重做。届时的后备方案是**访问点保活**：每次变量下标访问之后插入一条以 `data` 为输入的空内联汇编（同 bdwgc 的 `GC_reachable_here`），让数据块的基址在之前的每个回收点都还活着。它不依赖第 4 条，代价是不含调用的 list 循环失去向量化，要先解决这部分性能损失。将来逃逸分析（5.2）如果要给头部加回 `noalias`，也要先换成这个方案。

### 5.2 演进路线

1. **逃逸分析（M5）**：在 IR 层判定对象是否逃出当前函数（被返回、被存入堆对象、被传给可能存储它的调用），不逃逸的直接栈分配。这是分配密集基准上收益最大的一步。
2. **替换 Boehm（M5 之后评估）**，二选一：
   - **RC + move 语义（Nim ORC 模型）**：编译期插入引用计数增减，配合 move 分析消除大部分计数操作，循环引用由 cycle collector 兜底。优点是延迟可预测、内存及时回收、对 FFI 友好；缺点是编译器复杂度高。
   - **精确分代 GC**：需要精确的栈图（stack map）与写屏障，吞吐更好，但与未来并发模型耦合更深。
3. 决策点放在 M5，前置条件是并发模型（第 9 节）已经明朗——可增长栈、并发标记与保守扫描互相冲突，必须一起定。

### 5.3 明确不做

**不引入 Rust 式的所有权 / 借用 / 生命周期语法。** typhoon 的目标用户是「写 Python 但要性能」的人，生命周期标注会直接摧毁学习曲线。在**不调用任何 C 函数**的代码中，内存安全靠 GC + 边界检查保证，而不是靠类型系统；一旦调用 `extern` 函数，边界的正确性与内存安全改由调用方遵守 C FFI 契约保证（RFC-0007 §4.7 #2）。

---

## 6. 编译器架构

编译器有两份实现：`crates/` 里用 Rust 写的（6.1–6.4），和 `compiler/` 里用 Typhoon 写的原生编译器（6.5），后者由前者移植而来。

### 6.1 Crate 划分（Rust workspace）

| crate | 职责 |
|---|---|
| `diag` | `Span`（file_id + 字节区间）、`Diagnostic`（message、主标签、次标签、note、help）、渲染器；lexer/parser/sema 都依赖它。渲染用 `annotate-snippets`（rust-lang 维护，cargo 已用、rustc 正在迁移）或 `ariadne` |
| `lexer` | 手写词法器；每个 token 带 span 与行首标记 `line_start`（RFC-0015 §4.2） |
| `parser` | 手写递归下降 + Pratt 表达式解析；语句以 `;` 结束，只有 RFC-0015 §4.4 的规则读取行首标记；带错误恢复（缺 `;` 时从下一行行首继续，否则跳过括号配平的余下部分直到 `;`、行首或顶层项）；泛型 `<>` 的推测解析与 `>>` 拆分 |
| `ast` | 纯数据结构，无逻辑；节点带 span |
| `std-sources` | 零依赖 crate（RFC-0012）：定义 `Targets`、`StdSourceModule`、`StdSources`、以 `include_str!` 内嵌的 `std/*.ty` 源码标准库清单（`STD_SOURCE_MODULES`），以及共享的 `<std>/...` 诊断原文与 import 路径段规则，供 `loader` 与 `sema` 共用 |
| `loader` | 模块发现（RFC-0005、RFC-0012）：经 `SourceProvider`（读文件、列目录；driver 用文件系统，测试与单文件入口用 `MemoryProvider`）加载用户模块，并按需加载被导入的源码 `std` 模块（路径登记为 `<std>/<rel>.ty`、禁止反向导入用户代码），检查导入环与路径冲突后按深度优先后序交给 sema；剩余虚拟/未知 `std.*` 路径标为 `ImportKind::Std` 而不读文件（RFC-0006）；`load_single_source` 统一服务所有单文件与 playground 入口 |
| `sema` | 名字解析、类型推断与检查、定值分析、单态化；内置虚拟标准库表（`stdlib.rs`，RFC-0006）并复用 `std-sources` 的 `Targets`；对源码 `std` 模块禁止 v1 `extern`、定义期检查全部泛型、调整 `<std>/...` 诊断并追踪原生专用源码 `std` 使用（RFC-0012）；类型经 interning 表示为 `TypeId`。`check_program` 与 `check_program_single_file` 检查 loader 组装的程序，`check_module` 仅保留给 sema 直接 AST 单测 |
| `ir` | **规划中，尚无这个 crate**：带类型的中间表示（CFG + 简单 SSA），后端无关，逃逸分析（M5）等优化放在此层。目前 `codegen` 与 `codegen-wasm` 直接下降 `sema` 输出的 typed HIR |
| `codegen` | typed HIR → LLVM IR；`emit_program` 接受检查过的 `hir::Program`，单文件入口 `compile_to_llvm_ir` 经 `loader::load_single_source` + `sema::check_program_single_file` 包装 |
| `codegen-wasm` | typed HIR → WebAssembly 二进制（`wasm-encoder` 直出），与 `codegen` 语义对齐；用于浏览器执行与 `typhoon build --target wasm`；同样有 HIR 入口 `emit_program` 与经 `load_single_source` 包装的 `compile_to_wasm`，并在编译期拒绝原生专用 C 调用、虚拟 `std` 与源码 `std` 模块（RFC-0007、RFC-0010、RFC-0012） |
| `runtime` | Rust `staticlib`，`extern "C"` 导出 `ty_alloc`、str/list/dict 操作、`ty_print_*`、`ty_panic` 以及标准库 I/O 入口（`io.rs`，RFC-0006） |
| `driver` | 串起整条管线：`compile_path` 与 `compile_source` 均经 `loader`（文件系统或 `load_single_source`）加载并检查整个程序，再调用 `clang` 链接或打包 wasm |
| `cli` | `typhoon build <file>`、`typhoon run <file>`、`typhoon emit-ir <file>`、`typhoon check <file>`，`<file>` 是入口文件；装 `memlimit` 的分配器，编译受内存上限约束（6.4） |
| `playground` | 浏览器里的单文件编译（经 `typhoon-loader::load_single_source` + `MemoryProvider`，RFC-0012 §4.7），放行虚拟与可移植源码 `std.*` 导入，拒绝原生专用使用与非 `std` `import`；编成 wasm 时同样受内存上限约束（6.4） |
| `memlimit` | 零依赖 crate：计数的全局分配器 `Capped`（包住系统分配器，统计存活字节，超限时调用钩子后拒绝分配）、上限公式 `Budget` 与 CLI / playground 两套实测常数、不分配内存的报错文本 `Message`（6.4） |

**手写 lexer/parser 而不是用 parser generator**：表达式 `{}` 与块 `{}` 的上下文区分、少数读取行首标记的换行规则、泛型 `<>` 推测与 `>>` 拆分、以及精准的错误恢复与诊断只有手写才能完全掌控。这也意味着放弃早期基于 nom 的解析实现。

**为什么不用 nom 做 parser**：(a) rustc 风格的带上下文报错来自 `Span` + `Diagnostic` + 渲染器这三件套，与用什么解析技术无关——rustc、Go、Swift、Zig、ruff 的 parser 全都是手写的；(b) nom 用在 parser 层有三个硬伤：`alt` 的回溯会放大工作量（现有仓库里 `expression = alt((sum, call))` 最坏会把 `call` 解析三次）、错误信息只有字节偏移量和组合子名字（说不出「这里期待 `{`」之类的上下文提示）、以及没有错误恢复，一次编译只能报一个错；(c) parser 性能根本不是编译速度的瓶颈，`clang -O2` 占绝对大头，何况在 token 流上手写递归下降通常比 nom 更快（ruff 从 lalrpop 换成手写 parser 后解析速度约翻倍）；(d) lexer 层手写同样极简，直接处理 f-string 插值洞与 span 映射。

`sema` 输出 typed HIR，代码生成后端直接从它下降。单态化发生在 sema 末尾（此时类型信息完整），HIR 里已经没有泛型。

### 6.2 后端策略（已决定：不用 inkwell）

**阶段一（M0–M4）：生成文本 LLVM IR。**

`codegen` 直接输出 `.ll` 文本，然后调用本机 clang 完成优化与链接：

```sh
clang -O2 out.ll libtyphoon_runtime.a -lgc -o out
```

理由：

- **零 FFI**：不链接 libLLVM，没有 unsafe，没有 llvm-sys 的版本绑定与构建脚本地狱。
- **CI 简单**：只需 `brew install llvm` / `apt install clang`。
- **代码量最小**：IR 打印器就是字符串拼接，可读、可 diff、可直接进 golden test。
- **优化效果与二进制 LLVM 完全一致**：优化由真正的 `-O2` 管线完成，我们不重复造轮子。

以 **LLVM 18+ 的 IR 语法**为准（opaque pointers，即统一的 `ptr` 而非 `i8*`）。

runtime 声明上的 `noalias` 和内存属性不只是优化提示：保守式 GC 的正确性依赖它们，改动之前先核对 5.1.1 的四条前提。

**阶段二（M5，需要 JIT 支撑 `typhoon run` 与 REPL 时）：** 自己写一个薄的 `llvm-sys` FFI 封装 crate，只封装 IR 构建 + ORC JIT 所需的最小子集（不做通用安全封装）。`codegen` 通过 trait 抽象输出目标，同时支持「文本 .ll」与「内存中 LLVM 模块」两条路径。

**备选方案**：如果 LLVM 依赖在 CI 上长期麻烦，退回 **C 后端**（Nim 路线），生成 C 再调 cc。保留这个选项，但不作为主路线。

#### 6.2.1 wasm 后端

> **暂停维护**：自 `v0.1.0`（自举里程碑）起，项目重心是自举的原生编译器，WebAssembly 后端（`--target wasm`）与浏览器 Playground 暂停维护；以后有需要，再在自举编译器上重新拾起。本节描述的是现有的 Rust 实现。

浏览器执行与 `typhoon build --target wasm` 走一条独立于 LLVM 的下降路径，由 `codegen-wasm` 承担。以下五条已定稿：

1. **runtime 单一实现**：`crates/runtime` 只有一份源码，既编译为原生 `staticlib`，也用 `cargo rustc --crate-type cdylib --target wasm32-unknown-unknown` 编译成一个 wasm 模块，导出同一套 `ty_*` C ABI、线性内存 `memory` 以及 wasm 专用的 `ty_rt_exit_reason() -> i32`（`0` 正常返回、`1` `process.exit`、`2` `main` 返回 `Err`、`3` panic，RFC-0010 §4.12 #3）。wasm 下只有四处不同：分配走 Rust 全局分配器且永不回收（v1 无 GC）；stdout / stderr 经宿主导入函数 `host_write(fd, ptr, len)` 输出；`ty_rt_exit` / `ty_panic` / `ty_process_exit` 记录退出原因并调用宿主导入的 `host_exit(code)` 后以 `unreachable` 陷入；标准库服务（RFC-0006 §4.9、RFC-0010 §4.13）经另外 12 个宿主导入函数交互：`host_read(fd, ptr, len)`、`host_open(ptr, len)`、`host_close(fd)`、`host_args_count()`、`host_arg_len(i)`、`host_arg_copy(i, ptr)`、`host_env_get(ptr, len)`、`host_clock(clock)`、`host_write_file(path_ptr, path_len, data_ptr, data_len)`、`host_list_dir(ptr, len)`、`host_stat(ptr, len)`、`host_take(ptr)`（共 14 个 `env.host_*` 导入）。宿主将所有地址与长度按无符号 32 位读取并做无溢出越界检查（越界即 trap）。runtime 模块总是导入全部 14 个宿主函数，每个宿主都要提供。原生行为不变。
2. **双模块共享内存**：用户程序是独立的第二个 wasm 模块，`import` runtime 实例的 `env.memory` 与用到的每个 `env.ty_*`。加载器先实例化 runtime（提供上述 14 个宿主函数），再用它的导出实例化用户模块，然后调用用户模块导出的 `_start`。加载器 JS 只有一份（`crates/driver/assets/loader.js`），`runTyphoon(options)` 接受 `stdout`、`stderr`、`stdoutBytes`、`stderrBytes`、`args`、`env`（仅查自身属性）、`stdin`（字节/字符串/流式读回调）、`readFile`、`writeFile`、`listDir` 和 `stat`（缺省时对应文件导入返回 `-4` `not supported on this host`），返回 `{ exitCode, trapped, exitReason }`（`exitReason` 取值为 `"return"` / `"exit"` / `"error"` / `"panic"` / `"pipe"` / `"trap"` / `"unknown"`；当 runtime 缺少 `ty_rt_exit_reason` 导出或返回未知码时为 `"unknown"`）；CLI 内嵌它并在 Node 下接入 `node:fs`（标准流写入按 RFC-0010 §4.2 #9 循环续写、重试 `EINTR`、`Atomics.wait` 等待 `EAGAIN`、遇 `EPIPE` 以状态 141 和 `exitReason: "pipe"` 结束），playground 也用它。
3. **`wasm-encoder` 直出**：不经过 LLVM、也不经过文本 WAT，`codegen-wasm` 把 typed HIR 直接下降成二进制模块——HIR 的结构化控制流与 wasm 的 `block` / `loop` / `if` / `br` 一一对应。指针是 i32，因此布局是 target-aware 的：指针 4 字节，`str` / `list` 的头部字段顺序与原生一致，只有指针宽度不同；`int` = i64、`float` = f64、`bool` 在局部变量里是 i32、在内存里是 i8。
4. **字符串字面量用被动数据段**：用户字符串字面量放进 passive data segment，`_start` 里先 `ty_alloc_atomic` 分配、写入 `{byte_len, char_len}` 头部，再用 `memory.init` 拷贝字节，指针存进 wasm global。这样字面量与运行时分配共用同一个堆，不需要为静态数据预留地址空间。
5. **差分测试**：`tests/run/*.ty`、`examples/*.ty` 以及多文件目录用例（7.1）中，凡是两个后端都能编译的用例都在 wasmtime 下用相同的参数、环境变量、stdin 与同样内容的临时工作目录再跑一遍，与原生那一遍核对同一份预期：stdout 逐字节相同，`# exit:` / `# stderr:` / `# stderr-exact:` 同样生效；测试名为 `wasm/run/<name>`（目录用例是 `wasm/run/<dir>`）。两个后端的输出直接互比的是 `crates/driver/tests/wasm_vs_native.rs`，它用自己的一组边界程序比对 stdout 与退出码。包含原生专用使用（调用 C 函数，或使用 `std.signal`、`std.net`、`process.command` 等）的用例用 `# wasm: error <substring>` 断言 wasm 后端在编译期按规定拒绝（RFC-0007 §4.11 #1、RFC-0010 §4.5 #6、RFC-0013 §4.8）。`# wasm: skip <reason>` 仅保留给触及内存或栈资源边界的用例，`<reason>` 必须以 `memory` 或 `stack` 开头（RFC-0006 §4.11、§4.12 #8；harness 启动前确保 `RLIMIT_FSIZE` 为无限，RFC-0010 §4.14 #8）。此外每个产出的模块都用 `wasmparser` 校验，并对小程序做 `wasmprinter` 的 WAT 快照。

wasm 输出的性能不是 v1 的目标——第 2 节的基准比值一律只针对原生后端——正确性对齐才是。**双后端规则**由两条组成：**wasm 后端编译原生后端编译的每一个程序，除非该程序包含原生专用使用（RFC-0007 §4.10 #1、RFC-0010 §4.5 #6、RFC-0012 §4.6、RFC-0013 §4.8，即调用 C 函数、使用 `std.signal` / `std.net` 等原生专用虚拟 `std`，或导入/调用标为 `Targets::NativeOnly` 的源码 `std` 模块），此时 wasm 后端与 playground 以固定诊断在编译期拒绝；可移植（`Targets::Both`）源码 `std` 模块在两个后端与 playground 上一视同仁运行；**对两个后端都能编译的程序，在相同输入（参数、stdin、相对路径可见的文件系统状态、环境变量与时钟读数）且未触及资源限制（内存——含超过 `2^31 - 1` 字节的 wasm 宿主结果——、栈或文件大小上限 `RLIMIT_FSIZE`）且标准流写入未失败时，stdout、stderr、合并到同一文件/管道时的交错字节、写入文件内容与退出码必须逐字节一致（允许的差异仅有宿主缺少能力时返回的确定性结果与 flush 时机，RFC-0006 §4.11、RFC-0007 §4.10 #6、RFC-0010 §4.14）。

### 6.3 编译管线

```
entry file (.ty)
  → loader     (module graph: load user modules & imported embedded source `std` modules in DFS post-order, cycle check)
  → lexer      (tokens with spans and line-start marks; once per file)
  → parser     (AST; once per file)
  → sema       (whole program: name resolution → type inference/check → definite assignment → monomorphization ⇒ typed HIR)
  → codegen    (text LLVM IR)
  → clang -O2  (optimize + link with runtime & GC; in programs calling C, also compile linked .c sources and link archives)
  → dep check  (verify dynamic dependencies against the allowed system library list, RFC-0007 §4.5 #2)
  → native binary
```

独立的 `ir` 层（6.1）仍在规划中，加入后位于 `sema` 与 `codegen` 之间。

wasm 后端（6.2.1）从 typed HIR 处分叉，共用整个前端：

```
typed HIR
  → codegen-wasm (binary wasm module，wasm-encoder 直出)
  → <name>.wasm + typhoon_rt.wasm + loader.js
  → node / 浏览器 / wasmtime
```

`typhoon emit-ir` 在 `.ll` 这一步停下，用于调试与 golden test。

### 6.4 编译期内存上限

编译器并非对每种输入都线性：二十几个泛型函数、每层把参数复制成二元 tuple 往下传，源码只有 1 KB 多，类型却逐层翻倍，编译要几 GB 乃至更多。我们不逐个特性证明线性，而是在会编译任意输入的两个入口——`typhoon` 命令（仅 Unix，见“超限时”）与 playground——给编译的堆设一个总上限，超了就干净地报错退出。库调用方（driver 及其测试、其他直接用编译器 crate 的程序）不装这个分配器，不受约束。自举编译器也不设上限（6.5）。

**上限管哪几步**：只管编译器自己在内存里做的事——读源码、加载、检查、生成 LLVM IR 或 wasm 字节。CLI 检查完命令行（含 `--target` 等用法错误）才设限；这几步一返回，不论成败，立即解除（`MeteredFs::lift`），之后才写输出文件、建临时目录（`typhoon-build-*`、`typhoon-wasm-*`）、起子进程（`clang`，以及找 Boehm GC 时的 `brew --prefix`）、为依赖检查读回可执行文件、`run` 运行编出的程序。driver 为此把 `compile_path` 拆成 `compile_path_in_memory` 与 `Compiled::write` 两半，前一半只读文件（源码与 `@link` 输入的文件头），不写、不建目录、不起进程。所以超限只会发生在没有任何输出、临时目录和子进程的时候：`_exit(1)` 不留下东西，旧的输出原样保留；读回可执行文件、收集 `clang` 的输出都不受上限约束，子进程自己的内存本来就不计入。playground 的上限只在 `compile` / `compile_wasm` 内部（含结果的 JSON 序列化），返回前解除。

**上限的定义**：上限 = min(底数 + k × 源码字节, 封顶)，计的是**存活堆字节**，即编译器向分配器请求、尚未释放的字节数（不含系统分配器自身的开销）；增长中的 `realloc` 可能搬家，搬移期间新旧两块都计入（缩小按缩小后的大小计；系统分配器若为缩小而搬家，那一瞬间多出的至多一个旧块不计）。

计数：第一个分配内存的线程——CLI 与 playground 里都是主线程，它在起任何别的线程之前就已分配——缓存额度：一次从共享计数里预支 64 KiB。大多数释放只改线程本地的额度；大多数分配除此之外只以 Relaxed 读一次共享的换代计数，不对共享计数做原子读改写。共享计数最多比真实存活字节多 128 KiB。其余线程每次分配和释放都直接改共享计数，线程退出时不留下额度。共享计数的增加先比余量、再用一次 compare-and-swap 提交，别的线程不会看到加了又撤回的值；有上限时，加法溢出 `usize` 也按超限报告。下调上限会换代：线程手里的额度（预支的，或释放后留下的）下一次分配时全部还给共享计数，这次分配再按新上限提交；直到有一次分配在新上限内提交成功，线程才重新动用额度。新上限低于当前存活字节时，被拒之后释放出来的字节同样先还回去、重新核对，不会绕过新上限。这要求换限时没有别的线程正在分配（已读到旧上限的分配仍可能按旧值提交）；两个入口设限、换限时都只有主线程在分配。

| 入口 | 底数 | k | 封顶 | 源码字节 |
|---|---|---|---|---|
| CLI（`build` / `run` / `emit-ir` / `check`） | 256 MiB | 1024（每字节源码 1 KiB） | 无 | 入口文件加它导入的全部用户模块：loader 每读一个文件，先按文件大小抬高上限再读，读完按读到的长度结算；同一路径只计一次，取读到的最大长度（loader 为解释错误的 `import` 会重读文件），读取失败不计 |
| playground（`compile` / `compile_wasm` 各自一次） | 64 MiB | 1024 | 1 GiB，源码 960 KiB 起 | 编辑器里那一个文件的 UTF-8 字节数 |

内嵌的源码 `std` 模块不计入源码字节，由底数覆盖：它们固定、与用户程序的大小无关，全部导入也只要约 2.7 MiB；计入反而会让程序靠多导入 `std` 换来额外额度。

**playground 的封顶**：wasm32 的 `usize` 只有 32 位，64 MiB + 1024 × 源码字节在源码达到 4,128,768 字节（4032 KiB）时饱和成 `usize::MAX`，而那正是“无上限”。封顶 1 GiB 是 wasm32 内存 4 GiB 地址空间的四分之一，计数看不到的部分——分配器自身的开销与碎片、栈与静态数据、页面在 JS 与 wasm 之间复制的源码和结果——都落在余量里。按下文在 wasm32 上实测的最坏比例（`compile` 每字节源码 196 字节），超过约 5 MB 的程序即使正常也可能撞到封顶；playground 面向的是小程序。CLI 不封顶（内部用 `isize::MAX` 字节，只为在 32 位主机上不饱和成“无上限”），资源有限时用 `TYPHOON_MEMORY_LIMIT` 设固定值。

**常数的依据**（实测共享计数的峰值，即与上限比较的那个数；CLI 测的是 x86_64 Linux 上的原生构建，playground 测的是 Node 里运行的 wasm32 构建本身）：测量当时仓库的全部语料 751 个程序（`tests/run`、`tests/fail`、`examples`、`bench`、`site` 的单文件与多文件入口）在 CLI 的 `check`、wasm 编译与原生 `build -O0` 中，受限的这几步峰值不超过 3.8 MiB（`site/server.ty`）；例外是故意让 `match` 检查撞上步数上限的三个 `tests/fail/match_too_complex*.ty`，不超过 25 MiB。playground 的两个入口不超过 2.1 MiB，那三个例外不超过 13 MiB。语料里最大的入口文件只有 12 KB，所以另以五种形状生成了 0.4–8.7 MB 的普通大程序（成组的 struct / impl / 函数、一个函数里成千上万条并列的 `if`、长列表字面量、长串字符串拼接、大量函数调用，每种 0.4、1、2、4、8.7 MB）：每字节源码在 CLI 的 `check` 与原生编译中 86–169 字节，wasm 编译 88–131 字节；在 playground 的 `compile` 中 89–196 字节，`compile_wasm` 59–100 字节。其中 8 个（长列表字面量、最大的两个字符串拼接、最大的函数调用程序）在 wasm 编译时撞上 wasm 后端已有的局部变量数与数据段数限制而失败（master 上同样失败），不计入 wasm 编译的比例。

余量（上限 ÷ 峰值，取各程序中最小的）：CLI 对语料 70 倍，对那三个例外 10 倍，对生成的大程序至少 6.4 倍（`check` 与原生编译，长列表字面量最紧；wasm 编译至少 8.8 倍）。playground 对语料 36 倍，对那三个例外 5.3 倍；生成的大程序在 960 KiB 以内至少 6.1 倍，过了封顶点余量随程序变大而下降：1 MB 时至少 5.5 倍，2 MB 时至少 2.7 倍，4 MB 时至少 1.4 倍，8.7 MB 时长列表字面量要 1.6 GiB，撞上封顶，其余形状只剩 1.05–1.97 倍。

**超限时**：

- CLI 往 stderr 写两行，退出码 1：

  ```text
  error: compiling this program would take more than N MiB of memory
  help: set TYPHOON_MEMORY_LIMIT to a larger number of MiB, or to `off`, to allow more
  ```

  N 是上限向下取整到 MiB。报错在分配器里完成：文本格式化进栈上的固定缓冲区，用 `write(2)` 写出，然后 `_exit(1)`；整条路径不分配、不 panic、不跑析构，所以无论在编译器多深处超限都能报出来。这只在 Unix 上成立。其他平台没有已知不碰堆的写出与退出办法（`std` 的 stderr 句柄与 `process::exit` 都不保证），CLI 在那里不装这个分配器，编译不设上限；`TYPHOON_MEMORY_LIMIT` 照样按下文的语法检查，但不起作用。
- playground 编成的 wasm 里没有进程可退，又是 `panic = "abort"`：分配器记下上限并让这次分配失败，`std` 中止，实例 trap 回页面。`web/compiler.js` 从 trap 后的实例读出上限（`memory_limit_hit`），用 `__wbg_reset_state`（`web/build.sh` 给 wasm-bindgen 加 `--experimental-reset-state-function` 生成）换上同一编译模块的新实例，再显示与 CLI 同一行 error（help 换成指向 CLI 的一句）。涨到上限的旧线性内存不再被引用后由宿主回收，不保证立即释放。其他 trap 是编译器 bug，照旧报 crashed，同样换新实例。

**怎么调**：`TYPHOON_MEMORY_LIMIT` 未设置或为空时用默认上限；`off`（不分大小写）取消上限；只由 ASCII 数字组成的正整数是固定上限，单位 MiB，不再随源码增长，最大到 `usize` 能表示的字节数（64 位上是 17,592,186,044,415 MiB）。其他值——首尾空白、正负号、小数、单位、0、超出范围——都是用法错误，退出码 2。固定上限同样在内存里的几步结束后解除。`typhoon --help` 列出这个变量。playground 不可调。

**范围**：只约束编译器自己在内存里的那几步。`clang` 等子进程不计；编出来的程序运行时也不经过这个分配器：原生程序用 Boehm GC（5.1），wasm 程序用 wasm runtime 模块（`typhoon_rt.wasm`）自己的分配器，运行时性能不受影响。playground 里 JS 侧的内存（传入的源码字符串、返回的 JSON 及其解析结果）也不计。

**开销**：大多数分配多一次线程本地的加减和一次 Relaxed 原子读，大多数释放只多一次线程本地的加减。单独计时 `typhoon check`（不含 clang；x86_64 Linux 上与 master 交替，小程序各 200 次、0.2 MB 以上的生成程序各 30 次，比 CPU 时间的中位数）：1–3 ms 的小程序慢 1–3%，分配密集的泛型小程序（14 层的 `doubling`，约 30 ms）慢 6–7%，0.2–1.3 MB 的生成程序慢 0–2.5%。整次编译在噪声以内：`bench/compile_time.py` 与 master 交替三轮、每轮 10 次，前端加 IR 的中位数在 −3% 到 +3% 之间，含 clang 的总耗时在 −1% 到 +2% 之间。

**局限**：

1. 报错没有源码位置：分配器不知道是哪段代码让内存涨上去的。
2. 只限内存，不限时间：内存线性而时间超线性的输入（例如一个函数里几万个局部变量）照样慢。
3. 库调用方不受保护，只有 Unix 上的 `typhoon` 命令与 playground 装了这个分配器；其他平台的 `typhoon` 命令没有上限。
4. 计的是请求的字节，不是常驻内存，两者可以差得很远。请求了却没写过的页不占常驻内存，增长中的 `realloc` 搬移时新旧两块都计入，所以计数可以明显高于常驻内存：tuple 类的病态形状，计数峰值约是常驻内存的 2.2 倍，一个函数里 18 层的 tuple 嵌套计数 325 MiB、常驻只有 146 MiB，会被 256 MiB 的上限拒绝，而不设上限时 147 MiB 就能编完。反过来，常驻内存还含系统分配器的簿记、碎片与保留页、栈和二进制本身的映射，wasm 另有线性内存的高水位。撞上限时实测常驻内存为上限的 0.50–1.15 倍，没有固定比例；需要时用 `TYPHOON_MEMORY_LIMIT` 调整。
5. playground 里浏览器先于上限拒绝增长 wasm 内存时，按 crashed 处理。
6. 封顶处报错可能要等好几秒：CI 的 Node 检查里那个 4 MB 的程序在 1 GiB 上限下用时 6.8–7 秒才报错，这段时间页面没有响应。

### 6.5 自举编译器 `compiler/`

`compiler/` 是用 Typhoon 写的原生编译器，入口是 `compiler/main.ty`。起点编译器称为 stage0：stage0 编译 `compiler/` 得到 stage1，stage1 编译同一份源码得到 stage2，stage2 再编译一次得到 stage3。CI 对每个 PR 跑完整条链（7.1）。

**种子**：`v0.1.0` 自己仍以 Rust 版编译器为 stage0 构建。它发布之后，CI 与发布流程改用已发布版本的自举编译器作 stage0，称为种子，`v0.1.0` 就是第一个种子。`.github/bootstrap-seed.json` 是唯一的来源：写明版本，并钉死每个平台归档的 SHA-256。发布新版本后，改这一个文件就换了种子。由此有两条约束：

- `compiler/` 只能用种子已经支持的语言与标准库特性。新特性要等带有它的版本发布、种子换成那个版本之后，才能在 `compiler/` 里使用。
- stage1 是种子生成的代码，链接的却是当前源码构建的 runtime。改动 runtime 的 `ty_*` 接口时，种子生成的代码也要能继续链接、运行。

**目录**（自举闭环时的规模；行数是物理行，含空行与注释）：

| 目录 | 文件 | 行数 | 内容 |
|---|---:|---:|---|
| `support/` | 6 | 664 | 字节缓冲、带溢出检查的算术、路径，以及 list、set 与 key 的辅助函数 |
| `diag/` | 8 | 3,257 | `Span`、`Diagnostic`、源文件表与渲染器 |
| `lexer/` | 12 | 3,008 | 词法器与 token dump |
| `ast/` | 11 | 4,277 | 语法树节点与 AST dump |
| `parser/` | 22 | 8,191 | 递归下降 + Pratt 解析器 |
| `loader/` | 5 | 1,859 | 模块发现与导入图 |
| `stdsrc/` | 2 | 377 | 内嵌的源码标准库表 |
| `sema/` | 345 | 96,397 | 名字解析、类型检查、单态化、编译期反射、HIR 与 HIR dump |
| `codegen/` | 59 | 22,489 | HIR → LLVM IR 文本 |
| `driver/` | 21 | 5,970 | 命令行（`cli.ty`）、调用 `clang` 链接、`@link` 与动态依赖检查 |
| `main.ty` | 1 | 521 | 入口与 `--self-test` |
| 合计 | 492 | 147,010 | |

其中 222 个文件、77,598 行只有 `--self-test` 用到；编译器本身连同 `main.ty` 是 270 个文件、69,412 行。

**无环的模块组织**：导入不能成环（3.10），而解析器、检查器与代码生成的函数天然跨文件互相递归。做法是把一个阶段的状态放进一个 struct（`parser/state.ty` 的 `Parser`、`sema/state.ty` 的 `Checker`、`codegen/state.ty` 的 `Emitter`），每个实现文件声明自己的 `pub trait`，再写 `impl` 把它实现给这个 struct：

```typhoon
# sema/exprs_index.ty (excerpt)
pub trait IndexChecks {
    fn check_index(self, base: Expr, index: Expr, span: tuple<int, int, int>) -> HirExpr;
}

impl IndexChecks for Checker {
    fn check_index(self, base: Expr, index: Expr, span: tuple<int, int, int>) -> HirExpr {
        let value = self.check_expr(base);    # declared in sema/exprs_core.ty, not imported here
        ...
    }
}
```

trait 声明在本模块，满足孤儿规则；调用 trait 方法不需要导入 trait（3.10），所以两个文件可以互相调用而互不导入。各阶段的入口文件（如 `parser/mod.ty`、`sema/pipeline.ty`）负责把这些实现文件导入进程序。分派仍是静态的。整棵树的导入图因此无环，不需要另立模块组织 RFC。

**范围与边界**：

- **runtime 只有一份**：stage1、stage2、stage3，以及各阶段编出的原生 Typhoon 程序，都链接 Rust 构建的 `libtyphoon_runtime.a`（6.1 的 `runtime`），runtime 不移植。种子里已经链接了它发布时的 runtime；Rust 版编译器是 Rust 可执行文件，不链接它，只在调用 `clang` 链接产物时传入。
- **只有原生后端**：wasm 后端与 playground 只有 Rust 实现，且暂停维护（6.2.1）；`--target wasm` 是用法错误（退出码 2），报 ``error: target `wasm` is not supported in this compiler; only `native` is supported``。
- **不设内存上限**：6.4 的上限只在 Rust 版的 `typhoon` 命令与 playground 里生效。自举编译器按同样的语法检查 `TYPHOON_MEMORY_LIMIT`，不合法的值照样是用法错误，但合法的值不起作用。
- **源码标准库表是生成的**：`compiler/stdsrc/generated_table.ty` 由 `.github/scripts/gen_stdsrc.py` 从 `crates/std-sources` 的清单与 `std/*.ty` 源码生成，不手改；CI 用 `gen_stdsrc.py --check` 检查它没有漂移。
- **两份实现一起改**：CI 用 stage1 与 stage2 各跑一遍全部原生 golden，所以改动语言、标准库或诊断并带上新用例时，`crates/` 与 `compiler/` 要在同一个 PR 里改。两边都有隐藏的 `dump-tokens`、`dump-ast`、`dump-hir` 命令，输出规范化的中间结果，用来定位差异。

---

## 7. 测试与基准

### 7.1 Golden tests

- 成功用例放 `tests/run/*.ty`，在文件内用 `# expect: <line>` 注释声明期望的 stdout，**逐行比对**（顺序、数量都要一致）。还支持 `# arg: <value>`（命令行参数）、`# env: NAME=value`（环境变量，RFC-0010 §4.15 #1）、`# stdin: <line>`（追加 `<line>\n` 到标准输入）、`# stdin-file: <name>`（仅目录用例，原样读入夹具文件字节）、`# stderr-exact: <line>`（整段 stderr 逐字节比对，与 `# stderr:` 互斥）；这些指令的载荷保留原始空白不做 trim（RFC-0006 §4.12、RFC-0010 §4.15）。原生专用用例用 `# wasm: error <substring>` 断言 wasm 后端的编译期拒绝（RFC-0007 §4.11 #1、RFC-0010 §4.5 #6），与 `# wasm: skip <reason>` 互斥且不得出现在 `tests/fail` 中。每次运行（原生或 wasm）都在清空后的环境（仅含 `# env:` 变量；原生运行另外可能带上 harness 的 `TYPHOON_GC_STRESS`，见下一条）和各自全新的临时工作目录中执行：目录用例拷贝整个目录（含 `.ty` 源码，清单检查拒绝目录内存在符号链接），单文件用例使用空目录（RFC-0010 §4.15 #2–#4）。
- 失败用例放 `tests/fail/*.ty`，用 `# error: <substring>` 声明期望的诊断信息子串（子串匹配，避免绑定完整措辞）。
- 多文件用例是 `tests/run`、`tests/fail` 或 `examples` 下含 `main.ty` 的子目录，用例名取子目录名（`run/<dir>`、`wasm/run/<dir>`）；目录里的其他 `.ty` 文件是它的模块，非 `.ty` 文件可作文件夹具或 `@link` 链接的 `.c` 夹具（RFC-0007 §4.11 #3），指令只能写在 `main.ty` 里，`# error:` 匹配任何一个模块的诊断。测试驱动的清单检查拒绝一切会让用例静默不跑的布局：没有 `main.ty` 的子目录、与 `foo/` 用例并存的 `foo.ty`、写在 `main.ty` 之外的指令、`main.ty` 导入不到的 `.ty` 文件、单文件用例里对非 `std` 模块的 `import`，以及不合规的指令写法（如 `# wasm: skip` 原因不以 `memory`/`stack` 开头、同一用例写多条 `# wasm:`、或在 `tests/fail` 里写 `# wasm:`）。
- 原生用例另外会在 GC 压力模式下再跑一遍（5.1.1）：harness 自己的环境里有 `TYPHOON_GC_STRESS` 时，把它原样加进每个原生用例的环境；用例自己用 `# env:` 设了这个变量（设成空串也算）就以用例为准；wasm 运行只拿到 `# env:` 里的值。harness 的值不是 UTF-8 时，原生用例直接失败，而不是当成没设。CI 用 `TYPHOON_GC_STRESS=16,poison` 跑一遍 `cargo test --locked --workspace --test golden -- --skip wasm/`。
- **外部编译器模式**：`TYPHOON_COMPILER=<路径>` 让原生用例改用这个可执行文件，而不是进程内的 Rust 驱动：`tests/run` 与 `examples` 的用例用它 `build`，再运行产物；`tests/fail` 的用例用它 `check`，要求退出码是 1 并比对诊断。未设或为空时关闭。这个模式只测原生后端，不注册 `wasm/` 用例。带路径分隔符的相对路径在当前目录下找不到时，相对仓库根解析。
- **外部编译器与 GC 压力**：外部编译器自己也可能是 Typhoon 程序（6.5），会读 `TYPHOON_GC_STRESS`。默认（`TYPHOON_COMPILER_GC_STRESS` 未设、为空或为 `1`）时，harness 环境里的 `TYPHOON_GC_STRESS` 既传给编译器，也传给它编出的程序；设为 `0` 时从编译器的环境里去掉它，只压编出的程序；其他值让用例失败。之所以需要 `0`：几个故意用尽 `match` 检查步数的用例会让处于压力模式的编译器跑约二十分钟。
- **自举验证**：`.github/scripts/bootstrap.py --seed` 从 `.github/bootstrap-seed.json` 钉死的种子（6.5）开始依次构建 stage1、stage2、stage3，并要求：
  1. stage1、stage2、stage3 对 `compiler/main.ty` 的 `emit-ir` 输出逐字节相同。种子发布之后 `compiler/` 还会继续改，改到代码生成时两者的 IR 就会不同，所以默认不让种子执行 `emit-ir`，也不比较；加 `--stage0-ir` 则要求种子的 IR 也相同；
  2. stage2 与 stage3 的可执行文件在 Linux 上逐字节相同。在其他系统上，或带 `--observe-binary` 时，只报告是否相同，不作要求。stage1 与 stage2 的可执行文件是否相同始终只报告；
  3. stage1、stage2、stage3 都通过 `--self-test`，stage1 另在 `TYPHOON_GC_STRESS=16,poison` 下再通过一次；
  4. stage1 与 stage2 各自作为外部编译器通过全部原生 golden；stage2 再跑一遍，带 `TYPHOON_GC_STRESS=16,poison` 与 `TYPHOON_COMPILER_GC_STRESS=0`，压它编出的程序。每一遍都要求 0 个失败、0 个忽略、0 个被过滤掉。

  种子的归档只从 HTTPS 下载，并缓存在本地；每次运行都重新核对 SHA-256，不符就报错，既不使用也不覆盖。PR 工作流的 `bootstrap` 作业在 Linux 上运行它，发布工作流在 Linux 与 macOS 上运行它；`--skip-golden` 跳过第 4 项。不带 `--seed` 时，以 `--stage0` 指定的编译器（默认是 `target/release` 里的 Rust 版）作 stage0，此时默认要求四个阶段的 IR 都相同，`--no-stage0-ir` 不要求 stage0 的。
- 默认模式下，`tests/run` 与 `examples` 的每个用例由原生与 wasm 两个后端各编译、运行一遍，分别核对同一份预期（带 `# wasm:` 的例外见 6.2.1）；`tests/fail` 的用例只编译到报错、比对诊断，不运行，也没有 wasm 那一遍。`examples/` 下的示例同样带 `# expect:` 注释，纳入同一套驱动，保证文档里的例子永远是可运行且正确的。

```typhoon
# examples/hello.ty
# expect: Hello, Typhoon!

fn main() {
    print("Hello, Typhoon!");
}
```

### 7.2 基准

- 每个基准一个目录：`bench/<name>/main.ty` 与同目录下等价的 `main.go`。两份实现必须算法一致（同样的数据结构、同样的循环结构），否则比值没有意义。
- `bench/run.sh` 各跑 N 次取**中位数**，输出 typhoon 相对 Go 的耗时比值表。
- **目标是每个 PR 都跑基准**，比值回退超过阈值时 CI 标红：性能是可回归的功能，不是一次性冲刺。目前 PR 的 CI 还没有接入性能门禁，基准靠手动运行 `bench/run.sh`，有比值超出目标时它以非零状态退出。

---

## 8. 路线图

| 里程碑 | 内容 | 退出标准 |
|---|---|---|
| M0 重置 | 删除旧 crate 与注释掉的代码；新 workspace 骨架；安装工具链：`brew install llvm bdw-gc go`（Go 用于 bench 对照，当前开发机未安装 Go 与 bdw-gc）/ CI；runtime 骨架 + Boehm 链接；golden test 驱动 | `hello.ty` 编译运行通过 CI |
| M1 数值核心 | lexer/parser、`fn`、`int`/`float`/`bool`、运算符、`if`/`while`/`for range`、递归、`print`、类型检查 | fib / nbody / mandelbrot / spectral-norm ≤ 1.0x Go |
| M2 数据 | `struct` / `impl`（RFC-0001 前为 `class`）、`str`、`list<T>`、`tuple`、`for-in`、Boehm 接入 | binary-trees ≤ 2.0x、fannkuch ≤ 1.0x |
| W1 wasm 后端 | HIR → wasm、共享 runtime、CLI `--target wasm`、playground 在线执行 | 两个后端都能编译的 golden 用例在 wasmtime 下与原生输出逐字节一致（RFC-0007 §4.10 #6）；原生专用用例按 `# wasm: error` 断言在编译期拒绝；仅资源限制允许 `# wasm: skip`（RFC-0007 §4.11 #1） |
| M3 泛型与推断 | 泛型单态化、`dict`/`set`、推导式、`T \| None`、比较链、名义 trait 与运算符重载 | k-nucleotide ≤ 1.5x |
| M4 错误与模块 | `Result<T, E>` + `?`（RFC-0004，已实现）、模块与 `import`（RFC-0005，已实现）、第一批标准库 `std.env`/`std.io`/`std.fs`（RFC-0006，已实现）、C FFI（RFC-0007，已实现）、字符串运行时优化（已实现） | fasta / k-nucleotide ≤ 1.0x |
| H1 运行时服务 | `bytes` 与可增长缓冲区（[RFC-0009](rfcs/0009-bytes-and-buffers.md)，已实现）、标准库服务基础（stderr/`flush`、`exit`、环境变量、时间、信号、写文件、目录与文件类型查询，[RFC-0010](rfcs/0010-standard-library-services.md)，已实现）、复合赋值 `+=`（[RFC-0011](rfcs/0011-compound-assignment.md)，已实现） | `bytes`、stderr/`flush`、环境变量、时间、信号、写文件、目录操作与 `+=` 均有 golden 覆盖；长期运行进程的输出 1 s 内可见 |
| H2 网络与 HTTP | Typhoon 源码编写的 std 模块打包与加载（[RFC-0012](rfcs/0012-source-std-modules.md)，已实现）、原生 TCP 与 `poll` 事件循环（`std.net`，[RFC-0013](rfcs/0013-std-net.md)，已实现）、HTTP/1.1 服务端与静态文件及 JSON 写入器（`std.json`、`std.http.proto`、`std.http`，[RFC-0014](rfcs/0014-std-json-http.md)，已实现） | 源码 std 模块可随编译器打包并加载；原生 HTTP 服务端通过健壮性测试（400/404/405/431、路径穿越防护、慢连接隔离与 30 s 空闲超时） |
| H3 官网上线 | 官网服务（静态 playground 资源、`/healthz` 与 `/api/examples`、`/api/examples/<name>`、`/api/version` 只读 JSON 接口、访问日志，已实现）、distroless 镜像与 CI 构建（已实现）、压测与浸泡测试（已通过）；已上线 <https://typhoon.kilerd.me> | distroless 镜像 ≤ 40 MB 且启动 1 s 内 `/healthz` 返回 200、`docker stop` ≤ 2 s 优雅退出；单核 50 并发压测 `/healthz` ≥ 3,000 rps（p99 ≤ 20 ms）、50 KB 静态文件 ≥ 1,000 rps（p99 ≤ 50 ms）且 0 错误；1 h 浸泡 RSS 不持续上涨且 ≤ 64 MB；浏览器端到端跑通 playground 示例且经反向代理公网可访问 |
| B1 自举前置 | 带标签 `union`、纯 `enum` + `match`（[RFC-0008](rfcs/0008-enums-and-match.md)、[RFC-0018](rfcs/0018-tagged-unions-and-pure-enums.md)，已实现）、`std.process`（[RFC-0017](rfcs/0017-std-process.md)，已实现）、编译期反射（[RFC-0016](rfcs/0016-compile-time-reflection.md)，已实现）；多模块 `sema` 结构试排（已完成：按扩展 trait 拆分即可，见 6.5，不需要模块组织 RFC）；实测 `clang -O2` 编译约 3 万行程序的耗时与内存（已完成：B1 期间在 x86_64 Linux 上的一次性实测，生成的 30,291 行程序用时约 4.1 s，峰值约 171 MiB RSS；该程序不在仓库里） | `union` / `enum` + `match`、`std.process` 与编译期反射均有 golden 覆盖；`sema` 模块结构试排有结论；`clang -O2` 编译约 3 万行程序的耗时与内存有实测数据 |
| B2 前端移植 | 用 Typhoon 重写 `lexer`、`parser`、`ast`（已实现）；规范化 token / AST dump 差分（已通过：当时仓库的全部 1,037 个 `.ty` 文件与 Rust 版逐字节一致，含报错的文件） | 全部 golden 源码的规范化 token 与 AST dump 与 Rust 版编译器一致 |
| B3 sema 移植 | 用 Typhoon 重写 `loader` 与 `sema`（已实现）；规范化 HIR dump 与诊断差分（已通过：以当时 `tests/` 与 `examples/` 下全部 960 个 `.ty` 文件逐个作入口，`dump-hir` 的退出码、stdout 与 stderr 与 Rust 版逐字节一致，含报错的文件） | 全部 golden 的规范化 HIR dump 与 Rust 版一致，全部 fail 用例的诊断子串匹配 |
| B4 后端与驱动 | 用 Typhoon 重写原生 `codegen`、`diag`、`driver`、`cli`（runtime 保留 Rust，不含 wasm 后端与 playground）（已实现）；golden harness 支持外部编译器模式（已实现，见 7.1）；stage1 通过全部原生 golden 测试（自举闭环时共 898 项：884 个程序与 14 项 harness 自检） | stage1 通过全部原生 golden 测试 |
| B5 自举闭环 | stage0 → stage1 → stage2 → stage3 全链路验证（共用 Rust 构建的 runtime）、CI 接入与文档（均已实现，见 6.5 与 7.1）；CI 强制 stage1、stage2、stage3 的 `emit-ir` 输出逐字节一致（自举闭环时 stage0 是 Rust 版编译器，四个阶段都一致）、Linux 上 stage2 与 stage3 的二进制逐字节一致、stage1 与 stage2 各自通过全部原生 golden 测试（自举闭环时共 898 项），并报告 stage1 与 stage2 的二进制是否相同 | stage2 与 stage3 的 `emit-ir` 输出逐字节一致、Linux CI 上二进制逐字节一致；stage2 通过全部原生 golden 测试；CI 运行完整的 stage0 → stage3 |
| M5 性能与体验 | 逃逸分析、GC 替换评估、JIT `run`、诊断（ariadne / miette 风格）、formatter | binary-trees ≤ 1.0x |
| M6 并发 | 模型待定（见开放问题） | 待定 |

每个里程碑的退出标准都是**可测量的**：要么是 CI 上跑通的用例，要么是基准比值。没达到就不进下一阶段。

---

## 9. 开放问题

以下问题尚未决定，标注了希望决策的时点。

1. ~~**继承 vs traits/protocols**~~ **已决定（2026-10-12）**：名义 trait，不做继承，只有静态分派，见 3.11。仍然开放的子问题：带虚表的 trait 对象、条件 impl、supertrait。retroactive impl 由 RFC-0005 的孤儿规则解决（3.10）。
2. ~~**异常 vs Result**~~ **已决定（2026-12-11，RFC-0004）**：`Result<T, E>` + 后缀 `?`，用 `is Ok` / `is Err` 收窄，panic 保持不可捕获；两个后端都没有展开机制。不做 `raise` / `except` 语法皮肤，`try` / `except` / `finally` / `raise` 继续保留为关键字，留给将来可能的皮肤 RFC。
3. **并发模型**：goroutine + channel（需要可增长栈、调度器，与保守 GC 冲突）？async/await（需要状态机变换与运行时）？还是只提供 OS 线程 + 通道？该选择直接约束 GC 与栈设计，**必须与 M5 的 GC 决策一起做**；凡是引入多线程的选择都会让 5.1.1 的第 4 条前提失效，代码生成的 GC 安全约束要一起重新设计。在此之前，web 后端先用单线程事件循环库配合多进程扩容，语言级并发仍留待 M5/M6 决定。
4. ~~**运算符重载**~~ **已决定（2026-10-12）**：允许，dunder 方法、静态分派，见 3.11。反射运算符（`__radd__`）尚未决定。
5. **`str` 的索引语义**（**部分决定，M3 + RFC-0009**）：**切片 `s[a:b]`**：偏移以**码点**为单位，与 `len(s)`、`s.find(sub)` 的单位一致（`s[s.find(x):]` 即字面意思）；沿用 Python 语义：负偏移从末尾数，越界偏移截断到 `[0, len]` 而不是报错，省略的界即开头 / 结尾，空区间得到空串；不支持步长（`s[a:b:c]` 报错）；`bytes[a:b]` 采用同样规则但按字节偏移，list 切片暂不支持。码点偏移天然落在 UTF-8 边界上，不会切开字符。代价：纯 ASCII 串（`byte_len == char_len`）是 O(b − a) 的拷贝，非 ASCII 串需要一次 O(n) 扫描；单个 ASCII 字符的切片取自 runtime 的静态表，整串切片返回原串，两者都不分配。**字节访问（RFC-0009 §4.5）**：`s.byte_len()` 返回 O(1) UTF-8 字节长度，`s.encode()` 返回拷贝的 `bytes`。**仍未决定**：`s[i]` 本身依旧报错并提示改用迭代、切片、`find` / `split` 或 `s.encode()[i]`。
6. **debug 模式整数溢出 trap**：release 回绕已定；debug 下是否插入溢出检查并 panic（Rust 模型）？
7. ~~**`match` / `case`**~~ **已决定（2026-12-13，RFC-0008；2026-12-15，RFC-0015；2026-12-22，RFC-0018）**：`match x { P => { ... } }` 与带标签 `union` / 纯 `enum` 一并纳入，RFC-0015 §4.7 进一步支持整句位置的表达式级 `match`（分支块尾作为值）；编译期用 Maranget 有用性矩阵检查穷尽与可达（漏掉的情形和走不到的分支都是错误），`T | None`（可选类型）与 `Result<T, E>` 保持内建，由 `match` 直接匹配（`None` / `v`、`Ok(p)` / `Err(p)`）；`case` 保留并报迁移诊断。守卫、`if let`、`Pat => expr,` 简写与嵌套表达式 `match` 留给后续 RFC。
8. **Python 互操作**：是否永远不做？还是将来提供一个「用 CPython 作为外部进程/嵌入解释器」的桥接层，以便复用 numpy 之类的生态？目前立场是不做，但这是最容易被市场压力推翻的一条。
