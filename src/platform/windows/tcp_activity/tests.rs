use super::*;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

#[test]
fn tcp6_table_uses_the_sdk_offset_and_requires_the_complete_row() {
    let row_start = mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
    let mut buffer = vec![0; row_start + mem::size_of::<MIB_TCP6ROW_OWNER_PID>()];
    buffer[..4].copy_from_slice(&1_u32.to_ne_bytes());
    let pid_offset = row_start + mem::offset_of!(MIB_TCP6ROW_OWNER_PID, dwOwningPid);
    buffer[pid_offset..][..4].copy_from_slice(&42_u32.to_ne_bytes());
    let mut rows = table_rows::<MIB_TCP6ROW_OWNER_PID>(&buffer).unwrap();
    assert_eq!(rows.next().unwrap().dwOwningPid, 42);
    assert!(rows.next().is_none());
    assert!(table_rows::<MIB_TCP6ROW_OWNER_PID>(&buffer[..buffer.len() - 1]).is_err());
}

#[test]
fn tcp_table_bounds_the_native_size_and_retries_growth() {
    let mut calls = 0;
    let table = query_ip_helper_table(|buffer, size| {
        calls += 1;
        // SAFETY: query_ip_helper_table passes the address of its live size word.
        let size = unsafe { &mut *size };
        match calls {
            1 => {
                assert!(buffer.is_null());
                *size = 4;
                ERROR_INSUFFICIENT_BUFFER
            }
            2 => {
                assert_eq!(*size, 4);
                *size = 8;
                ERROR_INSUFFICIENT_BUFFER
            }
            _ => {
                assert_eq!(*size, 8);
                assert!(buffer.cast::<u32>().is_aligned());
                *size = 4;
                NO_ERROR
            }
        }
    })
    .unwrap();
    assert_eq!(calls, 3);
    assert_eq!(table.as_bytes(), &[0; 4]);

    let mut calls = 0;
    let result = query_ip_helper_table(|_, size| {
        calls += 1;
        // SAFETY: the helper supplies a live size word for each call.
        unsafe { *size += 4 };
        ERROR_INSUFFICIENT_BUFFER
    });
    assert!(result.is_err());
    assert_eq!(calls, 5);

    let result = query_ip_helper_table(|buffer, size| {
        // SAFETY: the helper supplies a live size word for each call.
        unsafe { *size += 4 };
        if buffer.is_null() {
            ERROR_INSUFFICIENT_BUFFER
        } else {
            NO_ERROR
        }
    });
    assert!(result.is_err());
}

#[test]
fn tcp_counters_require_a_successful_read_with_collection_enabled() {
    let counters = NetworkActivityCounters {
        bytes_in: 120,
        bytes_out: 56,
    };
    for (status, enabled, expected) in [
        (NO_ERROR, 0, None),
        (ERROR_ACCESS_DENIED, 1, None),
        (NO_ERROR, 1, Some(counters)),
        (NO_ERROR, u8::MAX, Some(counters)),
    ] {
        let actual = read_tcp_data_stats(|rw, rod| {
            rw.EnableCollection = enabled;
            rod.DataBytesIn = counters.bytes_in;
            rod.DataBytesOut = counters.bytes_out;
            status
        });
        assert_eq!(actual, expected);
    }
}

#[test]
fn tcp_connection_key_ignores_state_transitions_and_listeners() {
    let established = MIB_TCPROW_OWNER_PID {
        dwState: TCP_STATE_ESTABLISHED,
        dwLocalAddr: 1,
        dwLocalPort: 2,
        dwRemoteAddr: 3,
        dwRemotePort: 4,
        dwOwningPid: 42,
    };
    let syn_sent = MIB_TCPROW_OWNER_PID {
        dwState: TCP_STATE_SYN_SENT,
        ..established
    };
    let listener = MIB_TCPROW_OWNER_PID {
        dwState: 2,
        ..established
    };

    assert_eq!(
        tcp4_connection_key(&established),
        Some("tcp4:1:2:3:4".to_owned())
    );
    assert_eq!(
        tcp4_connection_key(&syn_sent),
        tcp4_connection_key(&established)
    );
    assert_eq!(tcp4_connection_key(&listener), None);
}

#[test]
fn table_rows_reads_tcp_owner_pid_rows() {
    // Each IPv4 TCP row contains state, local endpoint, remote endpoint, and owner PID.
    let rows = [
        [TCP_STATE_ESTABLISHED, 1, 2, 3, 4, 42],
        [TCP_STATE_ESTABLISHED, 5, 6, 7, 8, 99],
    ];
    let mut buffer = vec![0; MIB_TCPROW_OWNER_PID::TABLE_OFFSET];
    buffer[..4].copy_from_slice(&(rows.len() as u32).to_ne_bytes());
    for field in rows.into_iter().flatten() {
        buffer.extend_from_slice(&field.to_ne_bytes());
    }

    let parsed = table_rows::<MIB_TCPROW_OWNER_PID>(&buffer)
        .unwrap()
        .collect::<Vec<_>>();

    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].dwOwningPid, 42);
    assert_eq!(parsed[1].dwOwningPid, 99);
}

#[test]
fn table_rows_rejects_row_count_beyond_the_buffer() {
    let buffer = u32::MAX.to_ne_bytes();

    assert!(table_rows::<MIB_TCPROW_OWNER_PID>(&buffer).is_err());
}
