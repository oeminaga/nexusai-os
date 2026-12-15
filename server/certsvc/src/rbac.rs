use uuid::Uuid;

use crate::{
    auth::AuthenticatedUser,
    model::{Role, TenantScope},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RbacError {
    Forbidden,
    NotFound,
}

pub fn require_role(user: &AuthenticatedUser, role: Role) -> Result<(), RbacError> {
    if user.role == role {
        Ok(())
    } else {
        Err(RbacError::Forbidden)
    }
}

pub fn require_operator(user: &AuthenticatedUser) -> Result<(), RbacError> {
    require_role(user, Role::Operator)
}

pub fn tenant_scope(user: &AuthenticatedUser, tenant_id: Uuid) -> Result<TenantScope, RbacError> {
    match user.tenant_id {
        Some(own_tenant) if own_tenant == tenant_id => Ok(TenantScope::new(tenant_id)),
        Some(_) => Err(RbacError::NotFound),
        None => Err(RbacError::Forbidden),
    }
}

pub fn require_tenant_role(
    user: &AuthenticatedUser,
    tenant_id: Uuid,
    role: Role,
) -> Result<TenantScope, RbacError> {
    let scope = tenant_scope(user, tenant_id)?;
    require_role(user, role)?;
    Ok(scope)
}

pub fn require_request_reader(
    user: &AuthenticatedUser,
    tenant_id: Uuid,
) -> Result<TenantScope, RbacError> {
    let scope = tenant_scope(user, tenant_id)?;
    if matches!(user.role, Role::HospitalAdmin | Role::HospitalApprover) {
        Ok(scope)
    } else {
        Err(RbacError::Forbidden)
    }
}

#[derive(Clone, Copy)]
pub struct ApprovalActor {
    user_id: Uuid,
    tenant_id: Uuid,
}

impl ApprovalActor {
    pub const fn user_id(self) -> Uuid {
        self.user_id
    }

    pub const fn tenant_id(self) -> Uuid {
        self.tenant_id
    }
}

pub fn require_approval_actor(
    user: &AuthenticatedUser,
    tenant_id: Uuid,
) -> Result<ApprovalActor, RbacError> {
    let scope = require_tenant_role(user, tenant_id, Role::HospitalApprover)?;
    Ok(ApprovalActor {
        user_id: user.id,
        tenant_id: scope.tenant_id(),
    })
}

/// Who may read a tenant's accounts and account-change requests, and
/// acknowledge its break-glass banner (gate I6 part 3): an operator in any
/// visible tenant (not the reserved system tenant: that is the operators
/// page), an admin or approver in their own.  A hospital user of another
/// tenant gets `NotFound` exactly as from [`tenant_scope`].  Whether an
/// operator's tenant exists is the caller's lookup (404).
pub fn require_account_reader(
    user: &AuthenticatedUser,
    tenant_id: Uuid,
) -> Result<TenantScope, RbacError> {
    if user.role == Role::Operator {
        return operator_tenant(tenant_id);
    }
    require_request_reader(user, tenant_id)
}

/// Who may change a tenant's accounts and file or withdraw account-change
/// requests: an operator (any visible tenant) or an admin of the tenant.
/// The library decides the rest (decision table, `users::act`).
pub fn require_account_manager(
    user: &AuthenticatedUser,
    tenant_id: Uuid,
) -> Result<TenantScope, RbacError> {
    if user.role == Role::Operator {
        return operator_tenant(tenant_id);
    }
    require_tenant_role(user, tenant_id, Role::HospitalAdmin)
}

fn operator_tenant(tenant_id: Uuid) -> Result<TenantScope, RbacError> {
    if tenant_id == crate::audit::SYSTEM_TENANT {
        Err(RbacError::NotFound)
    } else {
        Ok(TenantScope::new(tenant_id))
    }
}
