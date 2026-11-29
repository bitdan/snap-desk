//! 本地诊断：详细错误日志（字段转义、脱敏、原因链、会话 id）、运行环境快照、
//! 日志目录的有限尾部读取与白名单清洗、诊断包打包。外壳负责定位日志目录、
//! 选择保存位置并生成运行时元数据。
pub mod catalog;
pub mod environment;
pub mod level;
pub mod logs;
pub mod package;
pub mod report;
