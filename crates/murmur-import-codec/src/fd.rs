//! Transfer exactly one file descriptor to the authenticated child; no pathname on IPC.
use crate::DecodeError as E;
use std::{
    fs::File,
    mem,
    os::fd::{AsRawFd, FromRawFd, RawFd},
    ptr,
};
pub(crate) fn send(socket: RawFd, file: &File) -> Result<(), E> {
    let mut byte = b'F';
    let mut io = libc::iovec {
        iov_base: ptr::from_mut(&mut byte).cast(),
        iov_len: 1,
    };
    // Native-word alignment is sufficient for CMSG macros on Darwin.
    let mut space = [0usize; 8];
    // SAFETY: buffers and iov outlive the call, size determined by native macros.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut io;
        msg.msg_iovlen = 1;
        msg.msg_control = space.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(mem::size_of::<RawFd>() as u32);
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_len = libc::CMSG_LEN(mem::size_of::<RawFd>() as u32);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        ptr::write_unaligned(libc::CMSG_DATA(header).cast(), file.as_raw_fd());
        if libc::sendmsg(socket, &msg, 0) != 1 {
            return Err(E::Io);
        }
    }
    Ok(())
}
pub(crate) fn receive(socket: RawFd) -> Result<File, E> {
    let mut byte = 0u8;
    let mut io = libc::iovec {
        iov_base: ptr::from_mut(&mut byte).cast(),
        iov_len: 1,
    };
    let mut space = [0usize; 8];
    // Called once inside a one-shot helper: return from any malformed message exits
    // the process and closes ALL descriptors the kernel may have installed.
    unsafe {
        let mut msg: libc::msghdr = mem::zeroed();
        msg.msg_iov = &mut io;
        msg.msg_iovlen = 1;
        msg.msg_control = space.as_mut_ptr().cast();
        msg.msg_controllen = mem::size_of_val(&space) as u32;
        if libc::recvmsg(socket, &mut msg, 0) != 1
            || byte != b'F'
            || msg.msg_flags & libc::MSG_CTRUNC != 0
        {
            return Err(E::Io);
        }
        let header = libc::CMSG_FIRSTHDR(&msg);
        if header.is_null()
            || (*header).cmsg_level != libc::SOL_SOCKET
            || (*header).cmsg_type != libc::SCM_RIGHTS
            || (*header).cmsg_len != libc::CMSG_LEN(mem::size_of::<RawFd>() as u32)
            || !libc::CMSG_NXTHDR(&msg, header).is_null()
        {
            return Err(E::Io);
        }
        let raw = ptr::read_unaligned::<RawFd>(libc::CMSG_DATA(header).cast());
        if raw < 3 {
            return Err(E::Io);
        }
        let file = File::from_raw_fd(raw);
        let flags = libc::fcntl(raw, libc::F_GETFL);
        if flags < 0 || flags & libc::O_ACCMODE != libc::O_RDONLY {
            return Err(E::Io);
        }
        Ok(file)
    }
}
