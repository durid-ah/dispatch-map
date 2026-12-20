"""fix events time_received timezone

Revision ID: a1b2c3d4e5f6
Revises: 58d821ac9576
Create Date: 2026-12-20 17:52:00.000000

"""
from typing import Sequence, Union

from alembic import op


# revision identifiers, used by Alembic.
revision: str = "a1b2c3d4e5f6"
down_revision: Union[str, Sequence[str], None] = "58d821ac9576"
branch_labels: Union[str, Sequence[str], None] = None
depends_on: Union[str, Sequence[str], None] = None


def upgrade() -> None:
    """Reinterpret stored naive-as-UTC event timestamps as America/New_York."""
    op.execute(
        "UPDATE events "
        "SET time_received = (time_received AT TIME ZONE 'UTC') AT TIME ZONE 'America/New_York'"
    )


def downgrade() -> None:
    """Revert event timestamps back to naive-as-UTC storage."""
    op.execute(
        "UPDATE events "
        "SET time_received = (time_received AT TIME ZONE 'America/New_York') AT TIME ZONE 'UTC'"
    )
