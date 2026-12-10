fn main() {
    match hypernet_nics::enumerate_adapters() {
        Ok(list) => {
            for a in &list {
                println!(
                    "{:<30} if_index={:<6} ipv4={:<16} status={} candidate={}",
                    a.name,
                    a.if_index,
                    a.ipv4.map(|i| i.to_string()).unwrap_or("-".into()),
                    a.oper_status,
                    a.is_candidate()
                );
            }
        }
        Err(e) => eprintln!("枚举失败: {e}"),
    }
}
